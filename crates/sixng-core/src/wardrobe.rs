//! Ped wardrobe meta resources (packs.rpf, 2,713 resources with struct
//! `f795e8ba`): per ped model, the variations it can wear and the parts each
//! one uses. Records link by u32 id, not by pointer:
//!
//! ```text
//! a9d57751 variation: 65121749 id, Scale, fb5bb20d list of {65121749 item id, StateName}
//! f795e8ba item:      65121749 id, Category (slot: eyes, hair, hats …),
//!                     080eec39 parent item (a colour variant points at its
//!                     base garment), e13ebaf8 layered-material preset
//!                     (`matlib`), 12f85293 tag map {Key, Item[u32]},
//!                     ebacf18c list of 37e52277 texture sets (64-bit texture hashes)
//! tag keys:           4bfd27dd head drawable, 023e5a2f hair / brows / body hair,
//!                     2a8cdb1d garment name (or a shape word), a9473ab4 style
//!                     (Casual, sports, swim …), e60617ae colour, fe330559 length
//! ```
//!
//! A tag value is the joaat of a drawable name prefix (`tanktopcasual_fr1_028`
//! for `tanktopcasual_fr1_028_disheveled_un_full`), but most garment names are
//! not recovered. The texture hashes of an item (and its parents) do lead to
//! the drawables, through the texture-users index: an item's drawable is the
//! model that uses most of its textures. Checked on the arcade zombie
//! resources: 84 of 118 variations get parts; a variation is either a
//! clothing set or a head set (head, eyes, teeth), so a full look is one of
//! each.
use crate::{meta7a::Meta, texusers::TexUsers};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Serialize)]
pub struct Part {
    pub item: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Name from the tag map (head, hair, garment), when it resolves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The drawable to use (`outfit --parts`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawable: Option<String>,
    /// Texture overrides of this item (`outfit --tex-remap`): the drawable's
    /// own texture -> the item's, for the diffuse (`ead733fc`) and normal
    /// (`Normal`) maps of its first texture set, where the drawable has one
    /// texture in that slot.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tex_remap: Vec<(String, String)>,
    /// Tag map entries whose values resolve (tag key hex -> words), along the
    /// chain, base item first: style, colour, length, dirt / blood presets
    /// (`AM_Dirtdefinition_BloodEffect`) …
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, Vec<String>>,
    /// Clothing colour (`pedtint`): the palette and tint rows the item or a
    /// parent sets; none when no item of the chain stores one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tint: Option<PartTint>,
    /// The drawable the tag map names outright (a head, a hair or brow
    /// placeholder, a garment whose tag is its name prefix with the fit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub named: Option<String>,
    /// Asset GUID (`41acf8eb`) of the chosen state, first along the chain:
    /// for hair, brows, beards and lashes the strand-groom asset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guid: Option<String>,
    /// Flat colour of the chosen state (`46d26d93`, ARGB), when not zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour: Option<[u8; 4]>,
    /// Colour word of the item's colour tag (`e60617ae`), first along the
    /// chain: black, blue, khaki … (`pedtint::COLOUR_WORDS`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour_tag: Option<&'static str>,
    /// Hair colour preset (tag `f7b14eb8`, hex), first along the chain: the
    /// key of `hairtone` for a hair, brow, lash or beard item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hair_preset: Option<String>,
    /// Direct hair colour set override on a hair item variant (tag `3938f375`,
    /// hex), first along the chain (e.g. `MultiColor_Brown_Blonde_000`,
    /// `Neon_Teal_000`): overrides the base `hair_preset` in `hair_tables.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hair_colour_set: Option<String>,
    /// Strand `MatMap` preset (tag `2cd31b46`, hex), first along the chain:
    /// keys `hair_tables.json["material_map_presets"]` (e.g.
    /// `Multi_Color_Highlights_012`, `LashesNatural_FR1_000`) to override
    /// per-guide variant thresholds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_map_preset: Option<String>,
    /// Painted hair layer set (tag `023e5a2f`, hex), first along the chain: the key of the head skin's hair
    /// layers (`hairtone::Table::under_layers`). Often the hash of the drawable name without `_full`, but an
    /// item can inherit another one from its parent (one story character's default ponytail does).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_set: Option<String>,
    /// A colour item (tag `b28c2b3f`): the strand colour set it gives every strand piece of one item category
    /// of the outfit (category hash, colour set name hash; hex). A story character's outfit carries one per
    /// category (hair, brows, lashes); it stands before the colour the hair item itself names. Read from the
    /// data and checked against game pictures of one character, not read from the game's code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strand_colour: Option<(String, String)>,
    /// Broad hair-colour family tag (`7b0e292d`, hex — e.g. `joaat("grey")`, `joaat("blonde")`,
    /// `joaat("brunette")`) on a hair-colour kit item (`b28c2b3f`), used as a fallback when
    /// `hair_tables.json` is unavailable on non-TOC installs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strand_colour_family: Option<String>,
    /// Layered-material preset (`e13ebaf8`, GarmentPreset) as hex, first
    /// along the chain: the key of the item's colours in the clothing
    /// material library (`matlib`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// The state the variation asks for (`StateName`), as hex.
    pub state: String,
    /// Colour and normal textures (`ead733fc`, `Normal`) of the chosen state
    /// of each chain item that names a colour texture, item first: a head's
    /// face. Many are in no store (the game builds body skin at run time).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skins: Vec<(String, String)>,
    /// Decorations the item lists (tag `d9f1087b`, decoration presets; the
    /// first chain item that lists any), as hex names of `peddeco` records:
    /// tattoos, makeup, body marks, garment prints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decorations: Vec<String>,
    /// The item category hash (`Category`, first along the chain), 0 when none.
    #[serde(skip)]
    pub category_hash: u32,
    /// Drawables that use the item's textures, with the number of textures
    /// shared (`pick` takes the best; `pedlook` prefers the model's own fit).
    #[serde(skip)]
    pub candidates: BTreeMap<String, usize>,
    /// Layer of the chosen state (`1d52bc91`, hex), first chain item that
    /// names one: the layer the regions of the item's own vertices belong
    /// to (mesh stream 13), which the hide masks of other items address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Hide masks of the chosen state (`35ff19d7`), first chain item that
    /// stores any: layer id (hex) -> 256-bit set over that layer's regions
    /// (hex, 64 digits, region 1 = lowest bit; see `mask_has`). Layer id
    /// `275822c4` (`joaat("self")`) is the part's own self-cull mask over
    /// vertex stream 13 byte 1 (`region2`), used on body skin, multi-piece
    /// piercings/jewellery, shoes, shorts, etc.; other layer ids hide other
    /// worn parts' stream 13 byte 0 regions at LOD 0.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hides: Vec<(String, String)>,
    /// LOD-tier cross-layer hide-mask overrides of that state (`3b7601de`):
    /// layer id (hex), LOD key (1 to 3), mask. At build time the game ORs
    /// each LOD override with the LOD 0 base mask (`hides`), and at render
    /// time selects the entry with the highest key <= the ped's active LOD.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hides_sub: Vec<(String, u32, String)>,
    /// Asset GUID of every state along the chain that names one: state name
    /// (hex) -> GUID. A hair item has `base`, `hairhidden` and often
    /// `hathairalt`, `helmethairalt`, `beaniehairalt`, `maskhairalt`,
    /// `bandanahairalt`, `hoodiehairalt`, `capbackwardshairalt`,
    /// `visorhairalt`: the hair asset worn under that headwear.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub state_guids: Vec<(String, String)>,
    /// Rig-preset hashes (`PropertyTags` key `0x179c8d5c` / `PROP_RIG_PRESETS`)
    /// carried by the item's active state (inheriting from its base state when
    /// the active state is an empty override), e.g. `Layer1_Neckwear` enable
    /// presets on closed-collar tops.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rig_presets: Vec<String>,
    /// Auxiliary rig/deform asset GUIDs (`Asset.b70a22c1` key `0x46e1a048`,
    /// `AssetName`) carried by the item's active state, whose `20e0f6ed`
    /// `PROP_RIG_PRESETS` entries drive cross-layer accessory shaping rigs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rig_asset_guids: Vec<String>,
}

fn mask_of(v: &Value) -> String {
    v.as_str().map(|s| s.to_ascii_lowercase()).unwrap_or_default()
}

/// Whether a hide mask (`Part::hides`) has region `n` (1-based): bit n - 1
/// of the set, whose hex digits run from the highest bit to the lowest.
pub fn mask_has(mask: &str, n: u32) -> bool {
    let Some(bit) = n.checked_sub(1) else { return false };
    let d = mask.as_bytes();
    let i = (bit / 4) as usize;
    i < d.len() && (d[d.len() - 1 - i] as char).to_digit(16).is_some_and(|x| x >> (bit % 4) & 1 == 1)
}

/// A part's tint, for `outfit --tint <drawable>=<spec>`.
#[derive(Debug, Clone, Serialize)]
pub struct PartTint {
    /// `<palette hex>:<row 0>.<row 1>.<row 2>`.
    pub spec: String,
    pub palette: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub palette_name: Option<&'static str>,
    /// Rows of tint 0, 1, 2 (255 = off); the export applies tint 0.
    pub rows: [u8; 3],
    /// The item of the chain that set the bytes.
    pub from_item: String,
    /// That item names no palette, so the default one is used.
    pub default_palette: bool,
}

/// The tint of an item chain (item first, then parents).
pub fn chain_tint(chain: &[&Value]) -> Option<PartTint> {
    let f = crate::meta7a::field_name;
    let u = |c: &Value, h: u32| c[f(h)].as_u64().unwrap_or(0);
    let items: Vec<crate::pedtint::ChainItem> = chain.iter().map(|c| (u(c, 0x6512_1749) as u32, u(c, 0x5ecf_9331) as u32, [0xc4d7_5d79, 0xf4fb_3dec, 0xab5d_2a85].map(|h| u(c, h).min(255) as u8))).collect();
    let t = crate::pedtint::resolve(&items)?;
    Some(PartTint { spec: t.spec(), palette: format!("{:08x}", t.palette), palette_name: crate::pedtint::palette_name(t.palette), rows: t.rows, from_item: format!("{:08x}", t.item), default_palette: t.default_palette })
}

/// Resolve a tag map (`12f85293`) into `out`: key hex -> resolved values.
fn tag_words(v: &Value, pre: &HashMap<u32, (String, String)>, out: &mut BTreeMap<String, Vec<String>>) {
    for t in v[crate::meta7a::field_name(0x12f8_5293)].as_array().into_iter().flatten() {
        let Some(k) = t["Key"].as_u64() else { continue };
        let words: Vec<String> = t["Item"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_u64())
            .filter_map(|x| {
                // a body-shape kit's preset item keys stay hashes
                // (`bodyshape::preset_items` looks them up)
                if crate::bodyshape::PRESET_ITEM_KEYS.contains(&(k as u32)) {
                    return Some(format!("{x:08x}"));
                }
                // `BodyShapePreset` identifies body-shape variations in
                // `pedlook::collect_body_preset_items`; recognise its hash
                // directly so body presets work even without `names.json`.
                if x as u32 == crate::meta7a::joaat("BodyShapePreset") {
                    return Some("BodyShapePreset".to_string());
                }
                pre.get(&(x as u32)).map(|p| p.0.clone()).or_else(|| crate::names::lookup(x as u32, crate::names::Ctx::Field).filter(|n| !n.is_empty()))
                    // a body-shape preset's profile word is kept as its hash
                    // when unnamed (`bodyshape::preset_controls` matches it)
                    .or_else(|| (k == 0xc2cf_c00a).then(|| format!("{x:08x}")))
                    // a skin tone name (`peddeco::SKIN_TONE_TAG`) stays a hash
                    .or_else(|| (k == crate::peddeco::SKIN_TONE_TAG as u64).then(|| format!("{x:08x}")))
                    // a skin overlay preset name (`skinoverlay::TAG`) stays a hash
                    .or_else(|| (k == crate::skinoverlay::TAG as u64).then(|| format!("{x:08x}")))
            })
            .collect();
        if !words.is_empty() {
            out.insert(format!("{k:08x}"), words);
        }
    }
    // Numeric property table (`9a289423`): record skin-overlay opacity
    // percentages (`skinoverlay::OPACITY_KEY`, 0..100 per preset in `37192355`)
    // so leaf items override their template's default 100% weight.
    let opacity_key = crate::skinoverlay::OPACITY_KEY as u64;
    for t in v[crate::meta7a::field_name(0x9a28_9423)].as_array().into_iter().flatten() {
        if t["Key"].as_u64() == Some(opacity_key) {
            let vals: Vec<String> = t["Item"].as_array().into_iter().flatten().filter_map(|x| x.as_i64().map(|n| n.to_string())).collect();
            if !vals.is_empty() {
                out.insert(format!("{opacity_key:08x}"), vals);
            }
        }
    }
}

/// The item's override textures: (slot, hash) from the first texture set
/// (`ebacf18c` / `e7cb9e1b`) along the chain that has any.
fn set_textures(chain: &[&Value]) -> Vec<(&'static str, u64)> {
    let f = crate::meta7a::field_name;
    for c in chain {
        for s in c[f(0xebac_f18c)].as_array().into_iter().flatten() {
            let e = &s[f(0xe7cb_9e1b)];
            let v: Vec<(&str, u64)> = [("diffusetex", e[f(0xead7_33fc)].as_str()), ("bumptex", e["Normal"].as_str())]
                .into_iter()
                .filter_map(|(k, x)| Some((k, u64::from_str_radix(x?, 16).ok().filter(|&h| h != 0)?)))
                .collect();
            if !v.is_empty() {
                return v;
            }
        }
    }
    Vec::new()
}

#[derive(Debug, Clone, Serialize)]
pub struct Variation {
    pub id: String,
    pub scale: Value,
    /// The variation's own tags (Style, BodyShapePreset …), as for parts.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, Vec<String>>,
    pub parts: Vec<Part>,
    /// Ids the variation lists that are not items of this resource: other
    /// variations it includes (an outfit names its head set, body set and
    /// body-shape preset this way).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub includes: Vec<String>,
}

/// joaat of every `_`-separated prefix of the drawable names -> (prefix, a
/// drawable with that prefix, `_full` ones first).
pub fn prefixes<'a>(names: impl Iterator<Item = &'a str>) -> HashMap<u32, (String, String)> {
    let mut m: HashMap<u32, (String, String)> = HashMap::new();
    for n in names {
        let parts: Vec<&str> = n.split('_').collect();
        for i in 1..=parts.len() {
            let p = parts[..i].join("_");
            let e = m.entry(crate::names::joaat_exact(&p)).or_insert_with(|| (p.clone(), n.to_string()));
            if !e.1.ends_with("_full") && n.ends_with("_full") {
                e.1 = n.to_string();
            }
        }
    }
    m
}

/// Three-character ped body-class token in a drawable name (e.g. `fr1`, `mr1`,
/// `fc1`, `mb1`, `mk1`, `mi1`).
fn body_class(name: &str) -> Option<&str> {
    name.split('_').find(|t| {
        let b = t.as_bytes();
        b.len() == 3 && matches!(b[0], b'f' | b'm') && matches!(b[1], b'r' | b'b' | b'o' | b'c' | b'k' | b'i' | b'0') && b[2].is_ascii_digit()
    })
}

/// The drawable that uses most of an item's textures (`_full` before cull
/// and LOD copies, then by name).
pub fn pick(counts: &BTreeMap<String, usize>) -> Option<String> {
    pick_for(counts, None, None)
}

/// Pick the best drawable for an item, preferring an explicit tag name when
/// present, and breaking texture-count ties by head prefix (for eyes/eyecaps),
/// ped body class (`fr1`, `mr1`, …), `_full`, then name.
pub fn pick_for(counts: &BTreeMap<String, usize>, ped_class: Option<&str>, head_prefix: Option<&str>) -> Option<String> {
    counts
        .iter()
        .max_by(|a, b| {
            let hp = |n: &str| head_prefix.is_some_and(|p| n.starts_with(p));
            let bc = |n: &str| ped_class.is_some_and(|c| body_class(n) == Some(c));
            a.1.cmp(b.1)
                .then(hp(a.0).cmp(&hp(b.0)))
                .then(bc(a.0).cmp(&bc(b.0)))
                .then(a.0.ends_with("_full").cmp(&b.0.ends_with("_full")))
                .then(b.0.cmp(a.0))
        })
        .map(|(n, _)| n.clone())
}

fn pick_with_name(counts: &BTreeMap<String, usize>, name: Option<&(String, String)>, ped_class: Option<&str>, head_prefix: Option<&str>) -> Option<String> {
    if let Some((prefix, fallback)) = name {
        let matched: BTreeMap<String, usize> = counts.iter().filter(|(k, _)| k.starts_with(prefix.as_str())).map(|(k, &v)| (k.clone(), v)).collect();
        return pick_for(&matched, ped_class, head_prefix).or_else(|| Some(fallback.clone()));
    }
    pick_for(counts, ped_class, head_prefix)
}

fn item_chain<'a>(it: &'a Value, items: &'a HashMap<u64, Value>) -> Vec<&'a Value> {
    let f = crate::meta7a::field_name;
    let mut chain = vec![it];
    while chain.len() < 8 {
        let last = chain[chain.len() - 1];
        let next = [0x080e_ec39u32, 0xe13e_baf8].iter().filter_map(|&k| last[f(k)].as_u64()).filter(|&x| x != 0).filter_map(|x| items.get(&x)).find(|n| !chain.iter().any(|c| std::ptr::eq(*c, *n)));
        match next {
            Some(n) => chain.push(n),
            None => break,
        }
    }
    chain
}

fn hashes64(v: &Value, out: &mut Vec<u64>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| hashes64(x, out)),
        Value::Object(m) => m.values().for_each(|x| hashes64(x, out)),
        Value::String(s) if s.len() == 16 => out.extend(u64::from_str_radix(s, 16).ok().filter(|&h| h != 0)),
        _ => {}
    }
}

/// Decode the variations of one wardrobe resource. `archive` restricts the
/// texture-linked models to that archive's entries (`packs.rpf`).
/// Tag keys whose words name an item's drawable: the head, a hair, brow or body hair piece, a style word, and
/// a lash piece (`2cd31b46`, e.g. `lashesnatural_fr1_000`).
const NAME_TAGS: [u32; 4] = [0x4bfd_27dd, 0x023e_5a2f, 0x2a8c_db1d, 0x2cd3_1b46];

pub fn variations(m: &Meta, pre: &HashMap<u32, (String, String)>, tu: &TexUsers, archive: &str) -> Vec<Variation> {
    let f = crate::meta7a::field_name;
    let get = |h: u32| -> Vec<Value> { m.objects(h).into_iter().filter_map(|o| m.object(h, o, 0)).collect() };
    let items: HashMap<u64, Value> = get(0xf795_e8ba).into_iter().filter_map(|v| Some((v[f(0x6512_1749)].as_u64()?, v))).collect();
    let tags = |v: &Value, key: u32| -> Vec<u32> {
        v[f(0x12f8_5293)].as_array().into_iter().flatten().filter(|t| t["Key"].as_u64() == Some(key as u64)).flat_map(|t| t["Item"].as_array().cloned().unwrap_or_default()).filter_map(|x| x.as_u64().map(|x| x as u32)).collect()
    };
    // model name -> its materials (for the override slots)
    let mut model_mats: HashMap<&str, Vec<u32>> = HashMap::new();
    for (mi, ms) in tu.material_models.iter().enumerate() {
        for &m in ms {
            let (id, name) = &tu.models[m as usize];
            if id.starts_with(archive) {
                model_mats.entry(name.as_str()).or_default().push(mi as u32);
            }
        }
    }
    // Infer the ped's body class (e.g. `fr1`, `mr1`) from any tag-resolved item
    // names in this resource, so texture-only ties on shared skin/clothing maps
    // stay on the right body class.
    let mut class_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for it in items.values() {
        for &k in &NAME_TAGS {
            for x in tags(it, k) {
                if let Some(p) = pre.get(&x).filter(|p| p.0.contains('_')) {
                    if let Some(bc) = body_class(&p.0) {
                        *class_counts.entry(bc).or_insert(0) += 1;
                    }
                }
            }
        }
    }
    let ped_class: Option<String> = class_counts.into_iter().max_by_key(|&(_, n)| n).map(|(c, _)| c.to_string());

    let mut out = Vec::new();
    for v in get(0xa9d5_7751) {
        // the items the variation lists (with the state it asks for), and the
        // ids that are not items of this resource: variations it includes
        let mut includes = Vec::new();
        let mut states: Vec<u64> = Vec::new();
        let mut links: Vec<&Value> = Vec::new();
        for ln in v[f(0xfb5b_b20d)].as_array().into_iter().flatten() {
            let Some(id) = ln[f(0x6512_1749)].as_u64() else { continue };
            match items.get(&id) {
                Some(it) => {
                    links.push(it);
                    states.push(ln["StateName"].as_u64().unwrap_or(0));
                }
                None => includes.push(format!("{id:08x}")),
            }
        }
        // If this variation is a head set, capture the head's stem (walking
        // parent chains) so eyes / eyecaps / lashes tie-break to the same head
        // rather than alphabetically.
        let head_prefix: Option<String> = links.iter().find_map(|it| {
            item_chain(it, &items).into_iter().find_map(|c| {
                tags(c, 0x4bfd_27dd).into_iter().find_map(|x| {
                    let p = pre.get(&x)?;
                    let stem = p.0.strip_suffix("_full").unwrap_or(&p.0);
                    Some(format!("{stem}_"))
                })
            })
        });
        let mut parts = Vec::new();
        for (it, want_state) in links.into_iter().zip(states) {
            let chain = item_chain(it, &items);
            let mut tex = Vec::new();
            chain.iter().for_each(|c| hashes64(c, &mut tex));
            let mut counts: BTreeMap<String, usize> = BTreeMap::new();
            for h in tex {
                let mut models: Vec<u32> = tu.users(h).iter().flat_map(|&mi| tu.material_models[mi as usize].iter().copied()).collect();
                models.sort();
                models.dedup();
                for mi in models {
                    let (id, name) = &tu.models[mi as usize];
                    if id.starts_with(archive) && !name.is_empty() {
                        *counts.entry(name.clone()).or_insert(0) += 1;
                    }
                }
            }
            let name = chain.iter().find_map(|c| NAME_TAGS.iter().flat_map(|&k| tags(c, k)).find_map(|x| pre.get(&x).filter(|p| p.0.contains('_'))));
            let category_hash = chain.iter().find_map(|c| c["Category"].as_u64().filter(|&x| x != 0)).unwrap_or(0) as u32;
            let decorations: Vec<String> = chain.iter().map(|c| tags(c, crate::peddeco::TAG)).find(|v| !v.is_empty()).unwrap_or_default().into_iter().map(|x| format!("{x:08x}")).collect();
            let category = chain.iter().find_map(|c| c["Category"].as_u64().filter(|&x| x != 0)).map(|h| crate::names::lookup(h as u32, crate::names::Ctx::Field).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("{h:08x}")));
            let drawable = pick_with_name(&counts, name, ped_class.as_deref(), head_prefix.as_deref());
            let named = name.filter(|p| p.0.split('_').any(crate::outfit::is_fit)).map(|p| p.1.clone());
            // the state the variation asks for, else the first, per chain item
            let state = |c: &Value| -> Option<Value> {
                let st = c[f(0xebac_f18c)].as_array()?;
                st.iter().find(|s| s["StateName"].as_u64() == Some(want_state)).or_else(|| st.first()).cloned()
            };
            let guid = chain.iter().filter_map(|c| state(c)).find_map(|s| s[f(0xe7cb_9e1b)][f(0x41ac_f8eb)].as_str().filter(|g| g.chars().any(|ch| ch != '0')).map(str::to_string));
            let skins: Vec<(String, String)> = chain
                .iter()
                .filter_map(|c| state(c))
                .filter_map(|s| {
                    let e = &s[f(0xe7cb_9e1b)];
                    let alb = e[f(0xead7_33fc)].as_str().filter(|g| g.chars().any(|ch| ch != '0'))?;
                    Some((alb.to_string(), e["Normal"].as_str().unwrap_or("0").to_string()))
                })
                .collect();
            let colour_tag = chain.iter().find_map(|c| tags(c, 0xe606_17ae).into_iter().find_map(crate::pedtint::colour_word)).map(|x| x.0);
            let colour = chain.iter().filter_map(|c| state(c)).find_map(|s| s[f(0x46d2_6d93)].as_u64().filter(|&x| x != 0)).map(|x| (x as u32).to_be_bytes());
            let hair_preset = chain.iter().find_map(|c| tags(c, crate::hairtone::TAG).into_iter().next()).map(|x| format!("{x:08x}"));
            let hair_colour_set = chain.iter().find_map(|c| tags(c, 0x3938_f375).into_iter().next()).map(|x| format!("{x:08x}"));
            let material_map_preset = chain.iter().find_map(|c| tags(c, 0x2cd3_1b46).into_iter().next()).map(|x| format!("{x:08x}"));
            let layer_set = chain.iter().find_map(|c| tags(c, 0x023e_5a2f).into_iter().next()).map(|x| format!("{x:08x}"));
            let mut tex_remap = Vec::new();
            if let Some(mats) = drawable.as_deref().and_then(|d| model_mats.get(d)) {
                for (slot, new) in set_textures(&chain) {
                    let mut own: Vec<u64> = mats.iter().flat_map(|&m| tu.materials[m as usize].slots.iter().filter(|s| s.0 == slot).map(|s| s.1)).collect();
                    own.sort();
                    own.dedup();
                    if let [old] = own[..] {
                        if old != new {
                            tex_remap.push((format!("{old:016x}"), format!("{new:016x}")));
                        }
                    }
                }
            }
            let mut tg = BTreeMap::new();
            chain.iter().rev().for_each(|c| tag_words(c, pre, &mut tg));
            let tint = chain_tint(&chain);
            let preset = chain.iter().find_map(|c| c[f(0xe13e_baf8)].as_u64().filter(|&x| x != 0)).map(|x| format!("{x:08x}"));
            let strand_colour = chain.iter().find_map(|c| {
                let v = tags(c, 0xb28c_2b3f);
                (v.len() >= 2).then(|| (format!("{:08x}", v[0]), format!("{:08x}", v[1])))
            });
            let strand_colour_family = chain.iter().find_map(|c| tags(c, 0x7b0e_292d).into_iter().next()).map(|x| format!("{x:08x}"));
            let masked = chain.iter().filter_map(|c| state(c)).find(|s| [0x35ff_19d7u32, 0x3b76_01de].iter().any(|&k| s[f(k)].as_array().is_some_and(|a| !a.is_empty())));
            let hides: Vec<(String, String)> = masked.iter().flat_map(|s| s[f(0x35ff_19d7)].as_array().cloned().unwrap_or_default()).map(|e| (format!("{:08x}", e["Key"].as_u64().unwrap_or(0)), mask_of(&e["Item"]))).collect();
            let hides_sub: Vec<(String, u32, String)> = masked
                .iter()
                .flat_map(|s| s[f(0x3b76_01de)].as_array().cloned().unwrap_or_default())
                .flat_map(|e| {
                    let k = format!("{:08x}", e["Key"].as_u64().unwrap_or(0));
                    e["Item"].as_array().cloned().unwrap_or_default().into_iter().map(move |x| (k.clone(), x["Key"].as_u64().unwrap_or(0) as u32, mask_of(&x["Item"])))
                })
                .collect();
            let layer = chain.iter().filter_map(|c| state(c)).find_map(|s| s[f(0x1d52_bc91)].as_u64().filter(|&x| x != 0)).map(|x| format!("{x:08x}"));
            let mut state_guids: Vec<(String, String)> = Vec::new();
            for s in chain.iter().flat_map(|c| c[f(0xebac_f18c)].as_array().into_iter().flatten()) {
                let name = format!("{:08x}", s["StateName"].as_u64().unwrap_or(0));
                if let Some(g) = s[f(0xe7cb_9e1b)][f(0x41ac_f8eb)].as_str().filter(|g| g.chars().any(|ch| ch != '0')) {
                    if !state_guids.iter().any(|x| x.0 == name) {
                        state_guids.push((name, g.to_string()));
                    }
                }
            }
            // Collect state-level `PROP_RIG_PRESETS` tags and auxiliary deform /
            // rig-preset asset GUIDs for `want_state` across the item chain,
            // falling back to base states only when `want_state` carries none.
            let (rig_presets, rig_asset_guids) = chain_state_rigs(&chain, want_state);
            parts.push(Part { layer, hides, hides_sub, state_guids, rig_presets, rig_asset_guids, item: format!("{:08x}", it[f(0x6512_1749)].as_u64().unwrap_or(0)), category, name: name.map(|p| p.0.clone()), drawable, tex_remap, tags: tg, tint, named, guid, colour, colour_tag, hair_preset, hair_colour_set, material_map_preset, layer_set, strand_colour, strand_colour_family, preset, state: format!("{want_state:08x}"), skins, decorations, category_hash, candidates: counts });
        }
        let mut tags = BTreeMap::new();
        tag_words(&v, pre, &mut tags);
        out.push(Variation { id: format!("{:08x}", v[f(0x6512_1749)].as_u64().unwrap_or(0)), scale: v["Scale"].clone(), tags, parts, includes });
    }
    out
}

/// Collect state-level `PROP_RIG_PRESETS` tags and auxiliary deform asset GUIDs
/// across an item inheritance chain.
///
/// Pass 1 scans exact `StateName == want_state` entries across the whole chain;
/// Pass 2 falls back to each item's base state (`st.first()`) ONLY when Pass 1
/// yielded neither rig presets nor deform asset GUIDs. This prevents a parent
/// template's default state (e.g. tucked-under) from leaking conflicting rig
/// presets onto a child item's distinct active state (e.g. over-collar) that
/// already provides its own deform asset.
fn chain_state_rigs(chain: &[&Value], want_state: u64) -> (Vec<String>, Vec<String>) {
    let f = crate::meta7a::field_name;
    let mut rig_presets: Vec<String> = Vec::new();
    let mut rig_asset_guids: Vec<String> = Vec::new();
    let prop_tags_key = f(0x3297_830d);
    let aux_assets_key = f(0xb70a_22c1);
    let asset_name_key = f(0xc028_5c24);
    let collect_state_rig = |s: &Value, presets: &mut Vec<String>, guids: &mut Vec<String>| {
        let pt = s.get("PropertyTags").or_else(|| s.get(&prop_tags_key)).and_then(Value::as_array);
        if let Some(arr) = pt {
            for entry in arr {
                if entry["Key"].as_u64() == Some(crate::bodyshape::PROP_RIG_PRESETS as u64) {
                    for h in entry["Item"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
                        let hex = format!("{:08x}", h as u32);
                        if !presets.contains(&hex) {
                            presets.push(hex);
                        }
                    }
                }
            }
        }
        let b7 = s[f(0xe7cb_9e1b)]
            .get(&aux_assets_key)
            .or_else(|| s[f(0xe7cb_9e1b)].get("b70a22c1"))
            .and_then(Value::as_array);
        if let Some(arr) = b7 {
            for entry in arr {
                if entry["Key"].as_u64() == Some(0x46e1_a048) {
                    let item = &entry["Item"];
                    if let Some(g) = item
                        .get("AssetName")
                        .or_else(|| item.get(&asset_name_key))
                        .and_then(Value::as_str)
                        .filter(|g| g.chars().any(|ch| ch != '0'))
                    {
                        let gl = g.to_ascii_lowercase();
                        if !guids.contains(&gl) {
                            guids.push(gl);
                        }
                    }
                }
            }
        }
    };
    if want_state != 0 {
        for c in chain {
            let Some(st) = c[f(0xebac_f18c)].as_array() else { continue };
            if let Some(s) = st.iter().find(|s| s["StateName"].as_u64() == Some(want_state)) {
                collect_state_rig(s, &mut rig_presets, &mut rig_asset_guids);
            }
        }
    }
    if rig_presets.is_empty() && rig_asset_guids.is_empty() {
        for c in chain {
            let Some(st) = c[f(0xebac_f18c)].as_array() else { continue };
            if let Some(base) = st.first() {
                collect_state_rig(base, &mut rig_presets, &mut rig_asset_guids);
            }
        }
    }
    (rig_presets, rig_asset_guids)
}

#[cfg(test)]
mod tests {
    #[test]
    fn mask_regions() {
        // 256 bits as 64 hex digits, highest first: regions 1, 4 and 65
        let m = format!("{}{:016x}{:016x}", "0".repeat(32), 1u64, 0b1001u64);
        assert!(super::mask_has(&m, 1) && super::mask_has(&m, 4) && super::mask_has(&m, 65));
        assert!(!super::mask_has(&m, 0) && !super::mask_has(&m, 2) && !super::mask_has(&m, 66) && !super::mask_has(&m, 300));
        assert!(super::mask_has("8000000000000000", 64) && !super::mask_has("", 1));
    }

    #[test]
    fn chain_tint_reads_the_item_fields() {
        let f = crate::meta7a::field_name;
        let item = |id: u64, pal: u64, t: [u64; 3]| serde_json::json!({f(0x6512_1749): id, f(0x5ecf_9331): pal, f(0xc4d7_5d79): t[0], f(0xf4fb_3dec): t[1], f(0xab5d_2a85): t[2]});
        let (leaf, base) = (item(0xaf83_57ac, 0, [255; 3]), item(0x3274_9a86, 0xa7c8_d8e0, [0, 156, 6]));
        let t = super::chain_tint(&[&leaf, &base]).unwrap();
        assert_eq!((t.spec.as_str(), t.palette_name, t.from_item.as_str(), t.default_palette), ("a7c8d8e0:0.156.6", Some("ped_tint_generic_clean"), "32749a86", false));
        assert!(super::chain_tint(&[&leaf]).is_none());
    }

    #[test]
    fn pick_prefers_most_textures_then_full() {
        let c = [("top_fr1_000_cull_00".to_string(), 3), ("top_fr1_000_full".to_string(), 3), ("brows_mi1_000_full".to_string(), 1)].into_iter().collect();
        assert_eq!(super::pick(&c).as_deref(), Some("top_fr1_000_full"));
    }

    #[test]
    fn pick_for_breaks_ties_by_head_prefix_and_body_class() {
        let body = [("hand_fc1_000_full".to_string(), 2), ("hand_fr1_000_full".to_string(), 2)].into_iter().collect();
        assert_eq!(super::pick_for(&body, Some("fr1"), None).as_deref(), Some("hand_fr1_000_full"));

        let eyes = [("cs_a_head_fr1_000_eyes_full".to_string(), 2), ("head_fr1_001_y_eyes_full".to_string(), 2)].into_iter().collect();
        assert_eq!(super::pick_for(&eyes, Some("fr1"), Some("head_fr1_001_y_")).as_deref(), Some("head_fr1_001_y_eyes_full"));
    }

    #[test]
    fn pick_with_name_prefers_tag_prefix_over_shared_dummy_texture() {
        let dummy = [("brows_mi1_000_full".to_string(), 1), ("hair_fr1_000_full".to_string(), 1)].into_iter().collect();
        let tag = ("hair_fr1_000".to_string(), "hair_fr1_000_full".to_string());
        assert_eq!(super::pick_with_name(&dummy, Some(&tag), Some("fr1"), None).as_deref(), Some("hair_fr1_000_full"));

        let tied = [("top_fr1_027_slim_full".to_string(), 2), ("top_fr1_028_slim_full".to_string(), 2)].into_iter().collect();
        let tag28 = ("top_fr1_028".to_string(), "top_fr1_028_slim_full".to_string());
        assert_eq!(super::pick_with_name(&tied, Some(&tag28), Some("fr1"), None).as_deref(), Some("top_fr1_028_slim_full"));
    }

    #[test]
    fn prefixes_resolve_garment_names() {
        let m = super::prefixes(["tanktopcasual_fr1_028_disheveled_un_cull_00", "tanktopcasual_fr1_028_disheveled_un_full"].into_iter());
        let h = crate::names::joaat_exact("tanktopcasual_fr1_028");
        assert_eq!(m[&h], ("tanktopcasual_fr1_028".to_string(), "tanktopcasual_fr1_028_disheveled_un_full".to_string()));
    }
}

/// Per-model variation lists (a packs PSO: map of model name hash -> items
/// `a5ea6310` {`fc7eaa76` variation id, `fee182a6` outfit type, Scale}). For
/// the arcade zombies they list exactly the clothing sets, each with its own
/// body scale; the outfit type is shared between models (the female and male
/// tactical sets have the same one). Head sets are not listed. Returns
/// variation id -> (model hash, outfit type, scale).
pub fn variation_lists(pso_json: &Value) -> HashMap<u32, (u32, u32, f64)> {
    let mut out = HashMap::new();
    for (k, objs) in pso_json["objects"].as_object().into_iter().flatten() {
        if !k.starts_with("78262a67") {
            continue;
        }
        for o in objs.as_array().into_iter().flatten() {
            let Some(model) = o["Key"].as_u64() else { continue };
            for it in o["Item"].as_array().into_iter().flatten() {
                if let (Some(v), Some(c)) = (it[crate::meta7a::field_name(0xfc7e_aa76)].as_u64(), it[crate::meta7a::field_name(0xfee1_82a6)].as_u64()) {
                    out.insert(v as u32, (model as u32, c as u32, it["Scale"].as_f64().unwrap_or(1.0)));
                }
            }
        }
    }
    out
}

/// Dirt presets from common.rpf's graphics definitions (`<CGraphicsDefinitionsData>`,
/// plain XML): per `DirtDefinitions` item its scalar settings, the cloth and
/// skin modifiers, the colour (`ColorLookup` resolved from `CannedColors`, RGB
/// 0..255) and the alpha mask (`AlphaMasksLookup` resolved from `AlphaChannels`:
/// dirt-mask texture channels with probabilities). Keyed by preset name.
pub fn dirt_presets(xml: &str) -> HashMap<String, Value> {
    use regex::Regex;
    let section = |name: &str| -> &str {
        let (a, b) = (format!("<{name}>"), format!("</{name}>"));
        xml.find(&a).and_then(|i| xml[i..].find(&b).map(|j| &xml[i + a.len()..i + j])).unwrap_or("")
    };
    let num = |s: &str| s.parse::<f64>().ok();
    let colour_re = Regex::new(r#"(?s)<Item\s+key="([^"]+)"\s+w="([^"]+)"\s+x="([^"]+)"\s+y="([^"]+)"\s+z="([^"]+)""#).unwrap();
    let colours: HashMap<&str, Value> = colour_re.captures_iter(section("CannedColors")).map(|c| (c.get(1).unwrap().as_str(), serde_json::json!([num(&c[3]), num(&c[4]), num(&c[5])]))).collect();
    let item_re = Regex::new(r#"(?s)<Item key="([^"]+)">(.*?)\n    </Item>"#).unwrap();
    let chan_re = Regex::new(r#"(?s)<Probability value="([^"]+)" />\s*<Channel value="([^"]+)" />"#).unwrap();
    let masks: HashMap<&str, Value> = item_re
        .captures_iter(section("AlphaChannels"))
        .map(|c| (c.get(1).unwrap().as_str(), serde_json::json!(chan_re.captures_iter(c.get(2).unwrap().as_str()).map(|m| serde_json::json!({"channel": num(&m[2]), "probability": num(&m[1])})).collect::<Vec<_>>())))
        .collect();
    let val_re = Regex::new(r#"<(\w+) value="([^"]+)" />"#).unwrap();
    let block_re = Regex::new(r#"(?s)<(\w+DirtModifiers)>(.*?)</\w+DirtModifiers>"#).unwrap();
    let text_re = Regex::new(r#"<(AlphaMasksLookup|ColorLookup)>([^<]*)</"#).unwrap();
    let mut out = HashMap::new();
    for c in item_re.captures_iter(section("DirtDefinitions")) {
        let body = c.get(2).unwrap().as_str();
        let mut m = serde_json::Map::new();
        let mut rest = body.to_string();
        for b in block_re.captures_iter(body) {
            let v: serde_json::Map<String, Value> = val_re.captures_iter(&b[2]).map(|x| (x[1].to_string(), serde_json::json!(num(&x[2])))).collect();
            m.insert(b[1].to_string(), Value::Object(v));
            rest = rest.replace(&b[0], "");
        }
        for x in val_re.captures_iter(&rest) {
            let v = match &x[2] {
                "true" => serde_json::json!(true),
                "false" => serde_json::json!(false),
                s => serde_json::json!(num(s)),
            };
            m.insert(x[1].to_string(), v);
        }
        for t in text_re.captures_iter(body) {
            m.insert(t[1].to_string(), serde_json::json!(&t[2]));
            match &t[1] {
                "ColorLookup" => m.insert("color_rgb".into(), colours.get(&t[2]).cloned().unwrap_or(Value::Null)),
                _ => m.insert("mask_channels".into(), masks.get(&t[2]).cloned().unwrap_or(Value::Null)),
            };
        }
        out.insert(c[1].to_string(), Value::Object(m));
    }
    out
}

#[cfg(test)]
mod dirt_tests {
    #[test]
    fn dirt_preset_resolves_colour_and_mask() {
        let xml = "<CGraphicsDefinitionsData>\n  <CannedColors>\n    <Item\n      key=\"Blood_Red\"\n      w=\"-1.000000\"\n      x=\"86.000000\"\n      y=\"20.000000\"\n      z=\"24.000000\"\n     />\n  </CannedColors>\n  <AlphaChannels>\n    <Item key=\"DIRT_MASK_FILTHY\">\n      <Name>DIRT_MASK_FILTHY</Name>\n      <Channels>\n        <Item>\n          <Probability value=\"50.000000\" />\n          <Channel value=\"2\" />\n        </Item>\n      </Channels>\n    </Item>\n  </AlphaChannels>\n  <DirtDefinitions>\n    <Item key=\"AM_Dirtdefinition_BloodEffect\">\n      <AlphaCurve value=\"1.500000\" />\n      <SkinDirtModifiers>\n        <DirtBoostStrength value=\"0.500000\" />\n      </SkinDirtModifiers>\n      <AlphaMasksLookup>DIRT_MASK_FILTHY</AlphaMasksLookup>\n      <ColorLookup>Blood_Red</ColorLookup>\n      <IgnoreZoneColor value=\"true\" />\n    </Item>\n  </DirtDefinitions>\n</CGraphicsDefinitionsData>\n";
        let p = super::dirt_presets(xml);
        let b = &p["AM_Dirtdefinition_BloodEffect"];
        assert_eq!(b["color_rgb"], serde_json::json!([86.0, 20.0, 24.0]));
        assert_eq!(b["mask_channels"][0]["channel"], serde_json::json!(2.0));
        assert_eq!(b["SkinDirtModifiers"]["DirtBoostStrength"], serde_json::json!(0.5));
        assert_eq!(b["AlphaCurve"], serde_json::json!(1.5));
        assert_eq!(b["IgnoreZoneColor"], serde_json::json!(true));
    }

    #[test]
    fn tag_words_resolves_body_shape_preset_without_name_dict() {
        let f = crate::meta7a::field_name;
        let bsp = crate::meta7a::joaat("BodyShapePreset") as u64;
        let v = serde_json::json!({
            f(0x12f8_5293): [
                {"Key": 0x2d49_7cdbu64, "Item": [bsp]},
                {"Key": 0xc2cf_c00au64, "Item": [0x1234_5678u64]},
                {"Key": 0x6b3f_b5a6u64, "Item": [0x1d61_da02u64]},
            ]
        });
        let mut out = std::collections::BTreeMap::new();
        super::tag_words(&v, &std::collections::HashMap::new(), &mut out);
        assert_eq!(out.get("2d497cdb"), Some(&vec!["BodyShapePreset".to_string()]));
        assert_eq!(out.get("c2cfc00a"), Some(&vec!["12345678".to_string()]));
        assert_eq!(out.get("6b3fb5a6"), Some(&vec!["1d61da02".to_string()]));
    }

    #[test]
    fn tag_words_preserves_skin_overlay_tag_and_opacity_override() {
        let f = crate::meta7a::field_name;
        let template = serde_json::json!({
            f(0x12f8_5293): [
                {"Key": crate::skinoverlay::TAG as u64, "Item": [0x3239_37a8u64]},
            ],
            f(0x9a28_9423): [
                {"Key": crate::skinoverlay::OPACITY_KEY as u64, "Item": [100]},
            ]
        });
        let leaf = serde_json::json!({
            f(0x9a28_9423): [
                {"Key": crate::skinoverlay::OPACITY_KEY as u64, "Item": [20]},
            ]
        });
        let mut out = std::collections::BTreeMap::new();
        super::tag_words(&template, &std::collections::HashMap::new(), &mut out);
        super::tag_words(&leaf, &std::collections::HashMap::new(), &mut out);
        assert_eq!(out.get("37192355"), Some(&vec!["323937a8".to_string()]));
        assert_eq!(out.get("ae947435"), Some(&vec!["20".to_string()]));
    }

    #[test]
    fn active_state_deform_asset_does_not_leak_parent_default_state_preset() {
        let f = crate::meta7a::field_name;
        let state_over = 0xaaaa_0001u64;
        let state_default = 0xbbbb_0002u64;
        let state_empty = 0xcccc_0003u64;
        let parent = serde_json::json!({
            f(0xebac_f18c): [{
                "StateName": state_default,
                "PropertyTags": [
                    {"Key": crate::bodyshape::PROP_RIG_PRESETS as u64, "Item": [0xdead_0001u64]}
                ],
                f(0xe7cb_9e1b): {
                    "Drawable": "0000000000000001",
                    f(0xb70a_22c1): [
                        {"Key": 0x46e1_a048u64, "Item": {"AssetName": "1111222233334444"}}
                    ]
                }
            }]
        });
        let child = serde_json::json!({
            f(0xebac_f18c): [
                {
                    "StateName": state_default,
                    f(0xe7cb_9e1b): {"Drawable": "0000000000000002"}
                },
                {
                    "StateName": state_over,
                    "PropertyTags": [],
                    f(0xe7cb_9e1b): {
                        "Drawable": "0000000000000002",
                        f(0xb70a_22c1): [
                            {"Key": 0x46e1_a048u64, "Item": {"AssetName": "aaaa555566667777"}}
                        ]
                    }
                },
                {
                    "StateName": state_empty,
                    f(0xe7cb_9e1b): {"Drawable": "0000000000000002"}
                }
            ]
        });
        // Active state `state_over` carried its own deform asset; it must NOT
        // pull `dead0001` or `1111222233334444` from parent's `state_default`.
        let (presets, guids) = super::chain_state_rigs(&[&child, &parent], state_over);
        assert!(presets.is_empty(), "unexpected leaked rig_presets: {:?}", presets);
        assert_eq!(guids, vec!["aaaa555566667777".to_string()]);
        // An empty override state with no rig data falls back to base states.
        let (fb_presets, fb_guids) = super::chain_state_rigs(&[&child, &parent], state_empty);
        assert_eq!(fb_presets, vec!["dead0001".to_string()]);
        assert_eq!(fb_guids, vec!["1111222233334444".to_string()]);
    }
}
