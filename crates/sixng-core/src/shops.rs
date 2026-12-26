//! Clothing, Barbershop & Tattoo store catalogs (`<work>/index/shops_v1.json`).
//!
//! Two-tier design so every platform gets full universal catalogs while
//! Windows x64 installs with table-of-contents access also get per-store
//! inventories, menu categories, display names, and prices:
//!
//! * **Tier A (universal, all platforms, zero TOC dependency):**
//!   - Master wardrobe catalog PSO in `packs.rpf` (struct `f795e8ba`): resolves
//!     clothing & barbershop (hair, beards, brows, lashes, makeup) items, parent
//!     chains (`TemplateName`), styling channels (`GarmentPreset`, `pedtint`
//!     palette/rows, flat colour, colour tag, albedo/normal overrides, `peddeco`
//!     garment graphic prints/decals), drawable names, and strand hair grooms
//!     (`hairlink`).
//!   - Tattoo / body decoration catalog (`peddeco::Catalogue`, struct `40e79f52`
//!     in `data.rpf`): skin-zone decorations (`Head`, `Upper`, `Lower`) with
//!     their `.ttpf` decal texture hashes for 2D preview and export.
//! * **Tier B (optional store inventories, TOC-backed via `gamecipher`):**
//!   - Scans protected PSOs in `pack/story000/story000.rpf` structurally by
//!     schema hash (zero hardcoded offsets):
//!     - shop-type & store inventories (`cbaf3e8b` -> `a0fdcba2`, `be8eeb8d`,
//!       `792235fd`, `89140876`, `2a3854f6`, `cd89d43a`),
//!     - item prices (`15ab6cf1` -> `1e28ed16` -> `005e3366`),
//!     - catalog item display-label hashes (`78a842ad`).
//!   - Resolves labels dynamically from `data.rpf` English text tables and
//!     `names::lookup` (zero hardcoded store or item names), falling back to
//!     clean generic labels with raw hex hashes preserved.
//!   - Gracefully omitted (`has_stores: false`) when TOC decryption or the
//!     story archive is unavailable, leaving 100% of Tier A catalogs usable.

use crate::classify::Kind;
use crate::export::Workspace;
use crate::meta7a::{self, joaat, Member, StructDef};
use crate::pso::{self, Pso};
use anyhow::{Context, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// On-disk cache schema version (`<work>/index/shops_v1.json`).
pub const VERSION: u32 = 6;

/// Lowercase 8-hex key of the `joaat("self")` self-cull hide mask in `35ff19d7`.
pub const SELF_HIDE_LAYER_HEX: &str = "275822c4";

/// Extract and normalize a non-zero `0x2758_22c4` (`joaat("self")`) 256-bit
/// self-hide mask from a state's `(layer_hex, mask_hex)` hides table.
pub fn extract_self_hide_mask(hides: &[(String, String)]) -> Option<String> {
    hides
        .iter()
        .find(|(layer, mask)| {
            layer.eq_ignore_ascii_case(SELF_HIDE_LAYER_HEX)
                && mask.bytes().any(|b| b != b'0')
        })
        .map(|(_, mask)| mask.to_ascii_lowercase())
}

/// Maximum protected PSO size read while scanning the story archive for shop catalogs.
const MAX_SHOP_PSO: u64 = 24 << 20;

/// PSO struct & member hashes for the wardrobe master catalog and Tier B shop catalogs.
mod hashes {
    // Master wardrobe catalog (`packs.rpf` PSO)
    pub const WARDROBE_ITEM: u32 = 0xf795_e8ba;
    pub const ITEM_ID: u32 = 0x6512_1749;
    pub const ITEM_PARENT: u32 = 0x080e_ec39;
    pub const ITEM_PRESET: u32 = 0xe13e_baf8;
    pub const ITEM_PALETTE: u32 = 0x5ecf_9331;
    pub const ITEM_TINT0: u32 = 0xc4d7_5d79;
    pub const ITEM_TINT1: u32 = 0xf4fb_3dec;
    pub const ITEM_TINT2: u32 = 0xab5d_2a85;
    pub const ITEM_TAGS: u32 = 0x12f8_5293;
    pub const ITEM_STATES: u32 = 0xebac_f18c;
    pub const STATE_ASSET: u32 = 0xe7cb_9e1b;
    pub const STATE_COLOUR: u32 = 0x46d2_6d93;
    pub const STATE_LAYER: u32 = 0x1d52_bc91;
    pub const STATE_HIDES: u32 = 0x35ff_19d7;
    pub const STATE_HIDES_SUB: u32 = 0x3b76_01de;
    pub const STATE_PROP_TAGS: u32 = 0x3297_830d;
    pub const ASSET_DRAWABLE: u32 = 0x41ac_f8eb;
    pub const ASSET_ALBEDO: u32 = 0xead7_33fc;
    pub const ASSET_AUX_ASSETS: u32 = 0xb70a_22c1;
    pub const ASSET_AUX_DEFORM_KEY: u32 = 0x46e1_a048;
    pub const ASSET_NAME_FIELD: u32 = 0xc028_5c24;

    // Wardrobe tag keys
    pub const TAG_COLOUR: u32 = 0xe606_17ae;
    pub const TAG_HAIR_COLOUR_SET: u32 = 0x3938_f375;
    pub const TAG_MAT_MAP_PRESET: u32 = 0x2cd3_1b46;
    pub const TAG_STRAND_COLOUR: u32 = 0xb28c_2b3f;
    pub const TAG_NAME_KEYS: [u32; 4] = [0x4bfd_27dd, 0x023e_5a2f, 0x2a8c_db1d, 0x2cd3_1b46];
    pub const MAP_KEY_FIELD: u32 = 0x6098_a50e;
    pub const MAP_ITEM_FIELD: u32 = 0x063f_a3f2;

    // Tier B: shop-type & store inventories PSO (`cbaf3e8b`)
    pub const SHOP_INV_ROOT: u32 = 0xcbaf_3e8b;
    pub const SHOP_MENU_TYPES_FIELD: u32 = 0x2110_2e94;
    pub const SHOP_TYPE_INVS_FIELD: u32 = 0xe85a_a04f;
    pub const SHOP_STORE_INVS_FIELD: u32 = 0x1c51_e604;

    pub const SHOP_MENU_TYPE: u32 = 0xa0fd_cba2;
    pub const SHOP_TYPE_HASH_FIELD: u32 = 0x38e4_fa9c;
    pub const MENU_CATS_FIELD: u32 = 0x6074_4126;
    pub const MENU_ITEMS_FIELD: u32 = 0x4df9_d633;

    pub const SHOP_MENU_CAT: u32 = 0x8914_0876;
    pub const COMMON_ID_FIELD: u32 = 0xe980_6307;
    pub const MENU_CAT_LABEL_FIELD: u32 = 0xa302_ab2e;

    pub const SHOP_MENU_ITEM: u32 = 0x2a38_54f6;
    pub const MENU_ITEM_LABEL_FIELD: u32 = 0xf0dc_c7bd;

    pub const SHOP_TYPE_INV: u32 = 0xbe8e_eb8d;
    pub const SHOP_STORE_INV: u32 = 0x7922_35fd;
    pub const STORE_TYPE_FIELD: u32 = 0x3165_b05d;
    pub const INV_ITEMS_PRIMARY: u32 = 0xa8a8_6a60;
    pub const INV_ITEMS_SECONDARY: u32 = 0xf7ca_4011;

    pub const SHOP_ITEM_REF: u32 = 0xcd89_d43a;
    pub const ITEM_REF_ID: u32 = 0xd3b3_60c4;

    // Tier B: item prices PSO (`15ab6cf1` -> `1e28ed16` -> `005e3366`)
    pub const COST_VALUE: u32 = 0x15ab_6cf1;
    pub const COST_RECORDS_FIELD: u32 = 0x68db_4c30;
    pub const COST_RECORD: u32 = 0x1e28_ed16;
    pub const COST_ENTRIES_FIELD: u32 = 0xc538_12ff;
    pub const COST_ENTRY: u32 = 0x005e_3366;
    pub const COST_AMOUNT_FIELD: u32 = 0x9ea8_b8f4;
    /// Primary purchase cost-type key (`1e28ed16.e9806307`) preferred over secondary entries.
    pub const COST_TYPE_BUY: u32 = 0xc96f_ec6b;

    // Tier B: catalog item metadata PSO (`78a842ad` + display-label table `be8d71a3` -> `102b3cf2`)
    pub const CATALOG_ITEM: u32 = 0x78a8_42ad;
    pub const CATALOG_LABEL_FIELD: u32 = 0x6c42_f444;
    pub const CATALOG_DISPLAY_ENTRY: u32 = 0xbe8d_71a3;
    pub const CATALOG_DISPLAY_SLOTS: u32 = 0xc9b8_217d;
    pub const CATALOG_DISPLAY_SLOT: u32 = 0x102b_3cf2;
    pub const CATALOG_DISPLAY_HASHES: u32 = 0x3342_9e55;
    /// `102b3cf2.3165b05d` slot key for localized item display titles (vs descriptions/subtitles).
    pub const DISPLAY_SLOT_TITLE: u32 = 0x1e32_a1bb;
}

/// Top-level browse mode for the Shops & Catalog UI and CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogKind {
    Clothing,
    Barbershop,
    Tattoo,
}

impl CatalogKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clothing => "clothing",
            Self::Barbershop => "barbershop",
            Self::Tattoo => "tattoo",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "clothing" | "clothes" | "cloth" | "garment" | "garments" => Some(Self::Clothing),
            "barbershop" | "barber" | "hair" | "hairstyle" | "hairstyles" | "beard" | "beards" | "makeup" => {
                Some(Self::Barbershop)
            }
            "tattoo" | "tattoos" | "ink" | "deco" | "decorations" => Some(Self::Tattoo),
            _ => None,
        }
    }
}

/// Styling channels carried by a master wardrobe catalog item (inherited along
/// its `TemplateName` parent chain). Maps directly onto `pedlook::LookPart` so
/// standalone clothing `Variation:` and `--variant N` render shop/player
/// colourways, presets, tints, and graphic prints identically to NPC outfits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemStyling {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preset_colours: Vec<Option<[u8; 3]>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint_palette: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint_rows: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint_from_item: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub tint_default_palette: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<[u8; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skins: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decorations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hair_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hair_colour_set: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_map_preset: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl ItemStyling {
    /// True when this catalog item carries any visual override beyond the raw
    /// unstyled drawable.
    pub fn has_visual_override(&self) -> bool {
        !self.skins.is_empty()
            || !self.decorations.is_empty()
            || self.tint_rows.is_some()
            || self.preset.is_some()
            || self.preset_colours.iter().any(Option::is_some)
            || self.colour.is_some()
    }

    /// Convert to a `wardrobe::PartTint` when tint rows are present.
    pub fn to_part_tint(&self) -> Option<crate::wardrobe::PartTint> {
        let rows = self.tint_rows?;
        let palette = self.tint_palette.clone()?;
        let pal_u32 = u32::from_str_radix(&palette, 16).unwrap_or(0);
        Some(crate::wardrobe::PartTint {
            spec: format!("{palette}:{}.{}.{}", rows[0], rows[1], rows[2]),
            palette,
            palette_name: crate::pedtint::palette_name(pal_u32),
            rows,
            from_item: self.tint_from_item.clone().unwrap_or_default(),
            default_palette: self.tint_default_palette,
        })
    }

    /// Resolve `colour_tag` back to the static `&'static str` used by `LookPart`.
    pub fn static_colour_tag(&self) -> Option<&'static str> {
        let t = self.colour_tag.as_deref()?;
        crate::pedtint::colour_word(joaat(t)).map(|x| x.0)
    }

    /// Resolve `(old_hash, new_hash)` `diffusetex`/`bumptex` remaps from this
    /// item's `skins` against `drawable_name`'s bound shader slots in
    /// `<work>/index/texture_users.jsonl.gz` (matching `wardrobe.rs` parity).
    pub fn resolve_tex_remap(&self, work: &Path, drawable_name: &str) -> Vec<(u64, u64)> {
        resolve_drawable_tex_remap(work, drawable_name, &self.skins)
    }
}

/// One resolved item in the Tier A universal catalog (enriched with Tier B
/// store, category, and price metadata when TOC data is available).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogItem {
    /// Lowercase 8-hex hash id (`KitName` for clothing/barbershop, `peddeco`
    /// `Decoration::name` for tattoos).
    pub id: String,
    pub id_hash: u32,
    pub kind: CatalogKind,
    /// Human-readable display label (resolved from game text tables when
    /// available, else cleaned drawable/slot/id fallback).
    pub label: String,
    /// Source 8-hex text-table label hash when `label` resolved from the game's
    /// English text tables (used for search and distinguishing localized names
    /// from drawable-stem fallbacks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_hash: Option<String>,
    /// UI filter bucket (`Tops`, `Bottoms`, `Full`, `Shoes`, `Hats`,
    /// `Accessories`, `Hair`, `Beards`, `Brows`, `Lashes`, `Makeup`,
    /// `Head`, `Upper`, `Lower`).
    pub slot: String,
    /// Wardrobe category word or hex (e.g. `"jackets"`, `"tshirts"`, `"hair"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Fit bucket: `"female"`, `"male"`, or `"unisex"`.
    pub fit: String,
    /// Resolved `packs.rpf` drawable name (clothing mesh or hair placeholder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawable: Option<String>,
    /// 16-hex asset GUID from the wardrobe item chain, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_guid: Option<String>,
    /// Visual styling channels carried by this catalog item (presets, tints,
    /// flat colour, albedo overrides, garment graphic prints/decals).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub styling: Option<ItemStyling>,
    /// Barbershop items: linked strand groom offsets in `packs.rpf` (`hairlink`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grooms: Vec<u64>,
    /// Tattoos: primary diffuse `.ttpf` 64-bit texture hash (16-hex) for 2D preview/export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture: Option<String>,
    /// Tattoos: all unique non-zero `.ttpf` decal texture hashes (16-hex) across layers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub textures: Vec<String>,
    /// Purchase price in in-game dollars from Tier B cost catalog, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<i32>,
    /// Indices into `ShopCatalog::stores` that stock this item (Tier B).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stores: Vec<u32>,
    /// Indices into `ShopCatalog::shop_types` that list this item (Tier B).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shop_types: Vec<u32>,
    /// Menu category labels under which this item appears in shops (Tier B).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub menu_categories: Vec<String>,
    /// Layer of the item's base state (8-hex, `wardrobe::Part::layer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Hide masks of the item's base state (`35ff19d7`): `(layer_hex, mask_hex)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hides: Vec<(String, String)>,
    /// LOD-tier cross-layer hide-mask overrides (`3b7601de`): `(layer_hex, lod_key, mask_hex)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hides_sub: Vec<(String, u32, String)>,
    /// State-level rig-preset hashes (`PropertyTags[PROP_RIG_PRESETS]`, 8-hex).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rig_presets: Vec<String>,
    /// Auxiliary deform/rig asset GUIDs (`Asset.b70a22c1[0x46e1a048]`, 16-hex).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rig_asset_guids: Vec<String>,
    /// Alternate wearable states of this item from `f795e8ba.States` (`0xebac_f18c`),
    /// populated whenever >=2 distinct `(drawable, self_hide_mask)` states exist
    /// OR a single state carries a non-zero `0x2758_22c4` (`self`) hide mask
    /// (base state first; empty for plain single-state items without self-cull).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<CatalogItemState>,
}

/// One wearable state of a clothing item from `f795e8ba.States` (`0xebac_f18c`),
/// e.g. tucked vs untucked, open vs half-open vs closed, sleeves rolled, hood up
/// vs down, cap forwards vs backwards, pants tucked into boots, or same-drawable
/// `0x2758_22c4` (`self`) sub-mesh expression / variant culling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogItemState {
    /// Lowercase 8-hex `StateName` hash (or `"00000000"` for synthetic sibling fallbacks).
    pub state_id: String,
    /// Dynamic human-readable label derived from drawable state tokens (e.g.
    /// `"Open · Untucked"`, `"Half-Open · Untucked"`, `"Closed · Tucked"`,
    /// `"Hood Up"`, `"Rolled Sleeves"`, `"Backwards"`).
    pub label: String,
    /// Resolved `packs.rpf` drawable name for this state (lowercase).
    pub drawable: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_guid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hides: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hides_sub: Vec<(String, u32, String)>,
    /// Non-zero 256-bit `0x2758_22c4` (`joaat("self")`) self-cull bitmask (64
    /// lowercase hex chars) from `hides`, tested against vertex stream 13 byte 1
    /// (`_REGION.y` / `region2`), when this state culls sub-meshes on its own
    /// drawable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_hide_mask: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rig_presets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rig_asset_guids: Vec<String>,
}

impl CatalogItemState {
    /// Effective non-zero `0x2758_22c4` (`self`) hide mask, preferring
    /// `self_hide_mask` and falling back to scanning `hides`.
    pub fn effective_self_hide_mask(&self) -> Option<&str> {
        if let Some(m) = self.self_hide_mask.as_deref() {
            if m.bytes().any(|b| b != b'0') {
                return Some(m);
            }
        }
        self.hides
            .iter()
            .find(|(k, m)| {
                k.eq_ignore_ascii_case(SELF_HIDE_LAYER_HEX) && m.bytes().any(|b| b != b'0')
            })
            .map(|(_, m)| m.as_str())
    }
}

/// Derive a clean human-readable state label dynamically from a garment
/// drawable's naming tokens (zero hardcoded item names).
pub fn garment_state_label(drawable: &str) -> String {
    let low = drawable_stem_key(drawable);
    let toks: Vec<&str> = low.split('_').collect();
    let garment_tok = toks
        .iter()
        .position(|t| is_body_fit_code(t))
        .and_then(|fi| fi.checked_sub(1).and_then(|i| toks.get(i).copied()))
        .or_else(|| toks.first().copied())
        .unwrap_or("");
    let is_hat = garment_tok.starts_with("hat") || garment_tok.starts_with("cap");
    let is_sleeve_garment = [
        "jacket",
        "shirt",
        "tshirt",
        "hoodie",
        "sweatshirt",
        "blazer",
        "coat",
        "vest",
        "polo",
        "sweater",
        "cardigan",
        "top",
        "blouse",
    ]
    .iter()
    .any(|p| garment_tok.starts_with(p));
    let mut parts: Vec<&'static str> = Vec::new();
    for &t in &toks {
        let lbl = match t {
            "o" => Some("Open"),
            "h" => Some("Half-Open"),
            "c" => Some("Closed"),
            "hu" => Some("Hood Up"),
            "hd" => Some("Hood Down"),
            "tu" => Some("Tucked"),
            "un" => Some("Untucked"),
            "ht" => Some("Half-Tucked"),
            "st" => Some("Side-Tucked"),
            "roll" | "rolled" => Some("Rolled Sleeves"),
            "mid" if is_sleeve_garment => Some("Rolled / 3/4 Sleeves"),
            "mid" => Some("Mid"),
            "short" => Some("Short"),
            "long" => Some("Long"),
            "tied" => Some("Tied"),
            "oc" => Some("Open Collar"),
            "cc" => Some("Closed Collar"),
            "boottuckmid" | "boottuck" => Some("Boot-Tucked"),
            "pulleddown" => Some("Pulled Down"),
            "calf" => Some("Calf"),
            "high" => Some("High"),
            "lw" => Some("Low-Waist"),
            "mw" => Some("Mid-Waist"),
            "hw" => Some("High-Waist"),
            "ws00" if is_hat => Some("Forwards"),
            "ws01" if is_hat => Some("Backwards"),
            "ws01" => Some("Style 1"),
            "ws02" => Some("Style 2"),
            "ws03" => Some("Style 3"),
            _ => None,
        };
        if let Some(l) = lbl {
            if !parts.contains(&l) {
                parts.push(l);
            }
        }
    }
    if parts.is_empty() {
        "Default".to_string()
    } else {
        parts.join(" · ")
    }
}

/// Disambiguate state labels across a garment's state list by dropping tokens
/// that are identical across every state (e.g. when every state is `Short · Open Collar`,
/// display `"Closed · Tucked"` vs `"Half-Open · Untucked"` vs `"Open · Untucked"`).
fn simplify_state_labels(states: &mut [CatalogItemState]) {
    if states.len() < 2 {
        return;
    }
    let tokenized: Vec<Vec<String>> = states
        .iter()
        .map(|s| s.label.split(" · ").map(str::to_string).collect())
        .collect();
    let common: HashSet<String> = tokenized[0]
        .iter()
        .filter(|tok| tokenized[1..].iter().all(|row| row.contains(tok)))
        .cloned()
        .collect();
    for (st, row) in states.iter_mut().zip(tokenized.iter()) {
        let diff: Vec<&str> = row
            .iter()
            .filter(|t| !common.contains(t.as_str()))
            .map(String::as_str)
            .collect();
        if !diff.is_empty() {
            st.label = diff.join(" · ");
        }
    }
    // If any two states still collide on label, append the differing raw token(s)
    // from their drawable stem so every option in UI/CLI is uniquely labeled.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for s in states.iter() {
        *counts.entry(s.label.clone()).or_default() += 1;
    }
    if counts.values().any(|&c| c > 1) {
        let raw_toks: Vec<Vec<String>> = states
            .iter()
            .map(|s| drawable_stem_key(&s.drawable).split('_').map(str::to_string).collect())
            .collect();
        let raw_common: HashSet<String> = raw_toks[0]
            .iter()
            .filter(|tok| raw_toks[1..].iter().all(|row| row.contains(tok)))
            .cloned()
            .collect();
        for (i, st) in states.iter_mut().enumerate() {
            if counts.get(&st.label).copied().unwrap_or(0) > 1 {
                let extra: Vec<&str> = raw_toks[i]
                    .iter()
                    .filter(|t| !raw_common.contains(t.as_str()))
                    .map(String::as_str)
                    .collect();
                if !extra.is_empty() {
                    st.label = format!("{} ({})", st.label, extra.join("_"));
                }
            }
        }
        // Multiple same-drawable self-cull states (e.g. expression masks with
        // an `_alt_00` sibling) can still share identical labels after raw
        // token expansion; disambiguate each colliding group with 1-based `#k`.
        let mut after: HashMap<String, usize> = HashMap::new();
        for s in states.iter() {
            *after.entry(s.label.clone()).or_default() += 1;
        }
        if after.values().any(|&c| c > 1) {
            let mut seen_idx: HashMap<String, usize> = HashMap::new();
            for st in states.iter_mut() {
                if after.get(&st.label).copied().unwrap_or(0) > 1 {
                    let k = seen_idx.entry(st.label.clone()).or_insert(0);
                    *k += 1;
                    st.label = format!("{} (#{})", st.label, *k);
                }
            }
        }
    }
}

/// Garment base key (`<prefix_><word>_<fit>_<num>`) shared by sibling drawable
/// states of the same garment (e.g. `shirttest_mr1_000_regular_o_oc_un_short_full`
/// and `shirttest_mr1_000_regular_c_oc_tu_short_full` -> `shirttest_mr1_000`).
pub(crate) fn garment_base_key(drawable: &str) -> Option<String> {
    let low = drawable_stem_key(drawable);
    let toks: Vec<&str> = low.split('_').collect();
    let fi = toks.iter().position(|t| crate::outfit::is_fit(t))?;
    if fi == 0 || fi + 1 >= toks.len() {
        return None;
    }
    if !toks[fi + 1].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(toks[..=fi + 1].join("_"))
}

/// Match a state query (`state_id` hex, drawable name/twin, exact/normalized
/// label, or token/substring such as `"open"`, `"tucked"`, `"hood up"`,
/// `"rolled"`, `"half"`) against a slice of [`CatalogItemState`].
pub fn find_state_in<'a>(states: &'a [CatalogItemState], query: &str) -> Option<&'a CatalogItemState> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() || states.is_empty() {
        return None;
    }
    let q_hex = parse_hex_id(&q).map(|h| format!("{h:08x}"));
    // 1. Exact state_id hex match
    if let Some(ref hx) = q_hex {
        if let Some(st) = states.iter().find(|s| s.state_id.eq_ignore_ascii_case(hx)) {
            return Some(st);
        }
    }
    // 2. Exact drawable or cull/undertshirt twin match
    if let Some(st) = states
        .iter()
        .find(|s| s.drawable == q || crate::pedlook::same_or_cull_twin_name(&s.drawable, &q))
    {
        return Some(st);
    }
    // 3. Exact case-insensitive label match (normalizing `_` / `·` / spaces; keep `-`
    //    separately so `"open"` never collides with `"half-open"` before `"open ..."`).
    let norm = |s: &str| {
        s.to_ascii_lowercase()
            .replace(['_', '·'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let norm_loose = |s: &str| norm(s).replace('-', " ");
    let q_norm = norm(&q);
    let q_loose = norm_loose(&q);
    if let Some(st) = states.iter().find(|s| norm(&s.label) == q_norm || norm_loose(&s.label) == q_loose) {
        return Some(st);
    }
    // 4. Label starts with query (e.g. `"open"` matches `"Open · Untucked"` ahead of `"Half-Open · Untucked"`).
    if let Some(st) = states.iter().find(|s| {
        let ln = norm(&s.label);
        ln.starts_with(&q_norm)
            && ln[q_norm.len()..]
                .chars()
                .next()
                .is_none_or(|c| c == ' ' || c == '(')
    }) {
        return Some(st);
    }
    // 5. All query words match whole tokens in the label (respecting hyphens first, then loose).
    let q_words: Vec<&str> = q_norm.split_whitespace().collect();
    if !q_words.is_empty() {
        if let Some(st) = states.iter().find(|s| {
            let ln = norm(&s.label);
            let lwords: Vec<&str> = ln.split_whitespace().collect();
            q_words.iter().all(|w| lwords.iter().any(|lw| lw == w))
        }) {
            return Some(st);
        }
        let q_lwords: Vec<&str> = q_loose.split_whitespace().collect();
        if let Some(st) = states.iter().find(|s| {
            let ln = norm_loose(&s.label);
            let lwords: Vec<&str> = ln.split_whitespace().collect();
            q_lwords.iter().all(|w| lwords.iter().any(|lw| lw == w))
        }) {
            return Some(st);
        }
        // 6. Substring fallback across label or drawable name
        if let Some(st) = states.iter().find(|s| {
            let ln = norm_loose(&s.label);
            let dn = s.drawable.replace('_', " ");
            q_lwords.iter().all(|w| ln.contains(w) || dn.contains(w))
        }) {
            return Some(st);
        }
    }
    None
}

/// Build fallback [`CatalogItemState`] entries by scanning sibling `_full`
/// drawables in an archive sharing the same garment base key (`<word>_<fit>_<num>`).
/// Used for character-specific garments outside the master shop catalog.
pub fn sibling_drawable_states<I, S>(drawable_name: &str, archive_drawables: I) -> Vec<CatalogItemState>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let Some(base) = garment_base_key(drawable_name) else {
        return Vec::new();
    };
    let mut sibs: Vec<String> = Vec::new();
    for raw in archive_drawables {
        let low = raw.as_ref().trim().to_ascii_lowercase();
        if !low.ends_with("_full") || low.contains("_cull") || low.contains("_fp") {
            continue;
        }
        if garment_base_key(&low).as_deref() == Some(base.as_str()) && !sibs.contains(&low) {
            sibs.push(low);
        }
    }
    if sibs.len() < 2 {
        return Vec::new();
    }
    sibs.sort();
    // Place the requested drawable first if present so index 0 is the current state.
    let cur_low = drawable_name.trim().to_ascii_lowercase();
    if let Some(pos) = sibs
        .iter()
        .position(|d| d == &cur_low || crate::pedlook::same_or_cull_twin_name(d, &cur_low))
    {
        if pos > 0 {
            let cur = sibs.remove(pos);
            sibs.insert(0, cur);
        }
    }
    let mut out: Vec<CatalogItemState> = sibs
        .into_iter()
        .map(|dr| CatalogItemState {
            state_id: "00000000".to_string(),
            label: garment_state_label(&dr),
            drawable: dr,
            asset_guid: None,
            layer: None,
            hides: Vec::new(),
            hides_sub: Vec::new(),
            self_hide_mask: None,
            rig_presets: Vec::new(),
            rig_asset_guids: Vec::new(),
        })
        .collect();
    simplify_state_labels(&mut out);
    out
}

impl CatalogItem {
    /// Match an alternate state on this item by `state_id` hex, drawable name,
    /// label, or state token (e.g. `"open"`, `"tucked"`, `"hood up"`).
    pub fn find_state(&self, query: &str) -> Option<&CatalogItemState> {
        find_state_in(&self.states, query)
    }

    /// Synthesize a [`crate::pedlook::LookPart`] from this catalog item's base
    /// state so cross-character shop garments carry full body/garment hide masks,
    /// `_cull_00`/`_undertshirt` twin triggers, accessory rig controls,
    /// texture remaps, presets, tints, and decorations identically to native
    /// wardrobe outfits. Returns `None` for non-drawable items (e.g. tattoos).
    pub fn to_look_part(&self, work: &Path) -> Option<crate::pedlook::LookPart> {
        self.to_look_part_for_state(work, None)
    }

    /// Like [`CatalogItem::to_look_part`], selecting an alternate retail state
    /// (`state_or_drawable` matched via [`CatalogItem::find_state`]) when
    /// provided so the returned [`crate::pedlook::LookPart`] carries that
    /// state's exact drawable, `layer`, `hides`, `hides_sub`, `rig_presets`,
    /// and `rig_asset_guids`.
    pub fn to_look_part_for_state(
        &self,
        work: &Path,
        state_or_drawable: Option<&str>,
    ) -> Option<crate::pedlook::LookPart> {
        let picked = state_or_drawable.and_then(|q| self.find_state(q));
        let dr = picked
            .map(|s| s.drawable.as_str())
            .or(self.drawable.as_deref())?
            .trim();
        if dr.is_empty() {
            return None;
        }
        let dr_low = dr.to_ascii_lowercase();
        let st = self.styling.as_ref();
        let tex_remap = match st {
            Some(s) if !work.as_os_str().is_empty() && !s.skins.is_empty() => {
                resolve_drawable_tex_remap_hex(work, &dr_low, &s.skins)
            }
            _ => Vec::new(),
        };
        let strands = self.kind == CatalogKind::Barbershop
            && (!self.grooms.is_empty()
                || crate::pedlook::is_strand_word(crate::pedlook::item_word(&dr_low)));
        let guid = picked
            .and_then(|s| s.asset_guid.clone())
            .or_else(|| self.asset_guid.clone());
        let layer = picked
            .and_then(|s| s.layer.clone())
            .or_else(|| self.layer.clone());
        let (hides, hides_sub) = match picked {
            Some(s) if !s.hides.is_empty() || !s.hides_sub.is_empty() => {
                (s.hides.clone(), s.hides_sub.clone())
            }
            _ => (self.hides.clone(), self.hides_sub.clone()),
        };
        let rig_presets = match picked {
            Some(s) if !s.rig_presets.is_empty() => s.rig_presets.clone(),
            _ => self.rig_presets.clone(),
        };
        let rig_asset_guids = match picked {
            Some(s) if !s.rig_asset_guids.is_empty() => s.rig_asset_guids.clone(),
            _ => self.rig_asset_guids.clone(),
        };
        let state = picked
            .map(|s| s.state_id.clone())
            .or_else(|| self.states.first().map(|s| s.state_id.clone()))
            .filter(|s| !s.is_empty() && s != "00000000");
        Some(crate::pedlook::LookPart {
            slot: crate::pedlook::slot_of(&dr_low),
            drawable: dr_low,
            item: self.id.clone(),
            state,
            strands,
            guid,
            tint: st.and_then(ItemStyling::to_part_tint),
            colour: st.and_then(|s| s.colour),
            colour_tag: st.and_then(ItemStyling::static_colour_tag),
            hair_preset: st.and_then(|s| s.hair_preset.clone()),
            hair_colour_set: st.and_then(|s| s.hair_colour_set.clone()),
            material_map_preset: st.and_then(|s| s.material_map_preset.clone()),
            layer_set: None,
            preset_colours: st.map(|s| s.preset_colours.clone()).unwrap_or_default(),
            preset: st.and_then(|s| s.preset.clone()),
            tex_remap,
            skins: st.map(|s| s.skins.clone()).unwrap_or_default(),
            found_by: "shop",
            skin_from: None,
            category: self.category.clone(),
            layer,
            hides,
            hides_sub,
            hair_state: None,
            state_guids: Vec::new(),
            decorations: st.map(|s| s.decorations.clone()).unwrap_or_default(),
            skin_tone: None,
            skin_overlays: Vec::new(),
            rig_presets,
            rig_asset_guids,
        })
    }
}

/// One shop-type entry from Tier B (`a0fdcba2` / `be8eeb8d`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShopType {
    pub hash: u32,
    pub hash_hex: String,
    pub label: String,
    pub item_count: usize,
    pub store_count: usize,
}

/// One individual store/branch inventory from Tier B (`792235fd`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShopStore {
    pub hash: u32,
    pub hash_hex: String,
    pub shop_type_index: u32,
    pub shop_type_hash: u32,
    pub label: String,
    pub item_count: usize,
}

/// One `"Sold in ..."` provenance entry for Model Viewer badges and CLI queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoldInEntry {
    pub shop_type: String,
    pub shop_type_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<i32>,
}

/// Filter parameters shared by `sixng shops` CLI and the GUI Shops view.
#[derive(Debug, Default, Clone)]
pub struct ShopQuery<'a> {
    pub kind: Option<CatalogKind>,
    pub shop_type: Option<&'a str>,
    pub store: Option<&'a str>,
    pub slot: Option<&'a str>,
    pub fit: Option<&'a str>,
    pub search: Option<&'a str>,
}

/// One Barbershop hair/beard/brow dye entry from the master wardrobe catalog
/// (`STRAND_COLOUR_TAG` `0xb28c2b3f`), linking a localized display name to its
/// `hair_tables.json` colour-set hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HairDyeItem {
    pub id: String,
    pub id_hash: u32,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_hash: Option<String>,
    /// Target strand category hash hex (e.g. `864b03ae` hair, `44d2709f` beard).
    pub category: String,
    /// Target `hair_tables.json` `colour_sets` hash (8-hex).
    pub colour_set: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<i32>,
}

/// Complete Tier A + optional Tier B Shops & Catalog index (`shops_v1.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShopCatalog {
    pub version: u32,
    /// True when Tier B (`story000.rpf` TOC shop inventories & prices) loaded.
    pub has_stores: bool,
    /// Explanation when Tier B is unavailable (e.g. non-Windows or missing TOC exe).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stores_note: Option<String>,
    #[serde(default)]
    pub shop_types: Vec<ShopType>,
    #[serde(default)]
    pub stores: Vec<ShopStore>,
    #[serde(default)]
    pub items: Vec<CatalogItem>,
    /// Barbershop hair/beard/brow dye items linking localized dye names to
    /// `hair_tables.json` colour-set hashes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hair_dyes: Vec<HairDyeItem>,
    /// In-memory lookup: normalized drawable stem -> indices into `items`.
    #[serde(skip)]
    by_drawable_stem: HashMap<String, Vec<usize>>,
    /// In-memory lookup: `id_hash` -> index into `items`.
    #[serde(skip)]
    by_id: HashMap<u32, usize>,
}

/// Parse a 32-bit hex catalog/item identifier, accepting an optional `0x`/`0X` prefix.
pub fn parse_hex_id(s: &str) -> Option<u32> {
    let trimmed = s.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

impl ShopCatalog {
    /// Cache path: `<work>/index/shops_v1.json`.
    pub fn path(work: &Path) -> PathBuf {
        work.join("index").join("shops_v1.json")
    }

    fn indexed(mut self) -> Self {
        self.by_drawable_stem.clear();
        self.by_id.clear();
        for (idx, it) in self.items.iter().enumerate() {
            self.by_id.entry(it.id_hash).or_insert(idx);
            let mut seen_stems: Vec<String> = Vec::new();
            if let Some(d) = it.drawable.as_deref() {
                let stem = drawable_stem_key(d);
                if !stem.is_empty() {
                    seen_stems.push(stem);
                }
            }
            for st in &it.states {
                let stem = drawable_stem_key(&st.drawable);
                if !stem.is_empty() && !seen_stems.contains(&stem) {
                    seen_stems.push(stem);
                }
            }
            for stem in seen_stems {
                self.by_drawable_stem.entry(stem).or_default().push(idx);
            }
        }
        self
    }

    /// Load a cached `shops_v1.json` if present and matching [`VERSION`].
    ///
    /// Peeks the `"version"` header in the first 128 bytes before reading the
    /// full file so stale older-version caches (e.g. `v1` after upgrading to
    /// `v2`) are rejected in microseconds without parsing megabytes of JSON.
    pub fn load(work: &Path) -> Option<ShopCatalog> {
        let path = Self::path(work);
        if !cache_header_version_matches(&path) {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        let cat: ShopCatalog = serde_json::from_slice(&bytes).ok()?;
        (cat.version == VERSION).then(|| cat.indexed())
    }

    /// Return cached `shops_v1.json` or build and persist it atomically.
    pub fn load_or_build(game_root: &Path, work: &Path) -> Result<ShopCatalog> {
        if let Some(c) = Self::load(work) {
            return Ok(c);
        }
        Self::build(game_root, work)
    }

    /// Build Tier A + best-effort Tier B from the indexed archives and write
    /// `<work>/index/shops_v1.json` atomically.
    pub fn build(game_root: &Path, work: &Path) -> Result<ShopCatalog> {
        let cat = build_catalog(game_root, work)?;
        let p = Self::path(work);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec(&cat)?;
        crate::atomic::write(&p, bytes)?;
        let gen = crate::names::work_dir_gen();
        cached_catalog_store(gen, work.to_path_buf(), cat.clone());
        Ok(cat)
    }

    /// Process-wide cached catalog (loads `shops_v1.json` or builds it once
    /// when `<work>` is configured). Returns `None` without a work folder or
    /// if `packs.rpf` is not indexed yet.
    pub fn get_cached(game_root: &Path) -> Option<&'static ShopCatalog> {
        let work = crate::names::work_dir()?;
        let gen = crate::names::work_dir_gen();
        if let Some(hit) = cached_catalog_read(gen, &work) {
            return Some(hit);
        }
        let _build_guard = CATALOG_BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cached_catalog_read(gen, &work) {
            return Some(hit);
        }
        let cat = Self::load_or_build(game_root, &work).ok()?;
        Some(cached_catalog_store(gen, work, cat))
    }

    /// Non-blocking read of the process-wide cached catalog or on-disk
    /// `<work>/index/shops_v1.json`.
    ///
    /// Safe to call from UI threads:
    /// - Returns immediately in O(1) when already cached in memory (even while
    ///   a background thread is running [`ShopCatalog::build`]).
    /// - Caches a negative/stale-file `(gen, path, mtime, len)` sentinel so an
    ///   older-version (`version != VERSION`) or unreadable `shops_v1.json` is
    ///   checked once and never re-read/re-parsed on every UI frame.
    /// - Never triggers [`ShopCatalog::build`]; returns `None` when
    ///   `shops_v1.json` has not been built yet or another thread holds the
    ///   load/build lock.
    pub fn get_if_loaded(work: &Path) -> Option<&'static ShopCatalog> {
        if work.as_os_str().is_empty() {
            return None;
        }
        let gen = crate::names::work_dir_gen();
        if let Some(hit) = cached_catalog_read(gen, work) {
            return Some(hit);
        }
        let path = Self::path(work);
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let sig = (meta.modified().ok(), meta.len());
        if cached_miss_matches(gen, work, sig) {
            return None;
        }
        let _build_guard = CATALOG_BUILD_LOCK.try_lock().ok()?;
        if let Some(hit) = cached_catalog_read(gen, work) {
            return Some(hit);
        }
        if cached_miss_matches(gen, work, sig) {
            return None;
        }
        #[cfg(test)]
        GET_IF_LOADED_DISK_PROBES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match Self::load(work) {
            Some(cat) => Some(cached_catalog_store(gen, work.to_path_buf(), cat)),
            None => {
                cached_miss_store(gen, work.to_path_buf(), sig);
                None
            }
        }
    }

    /// Every catalog item matching `drawable_name` (or its `_full` / `_cull_NN`
    /// / `_undertshirt` twin, including alternate states in `CatalogItem::states`).
    pub fn items_for_drawable(&self, drawable_name: &str) -> Vec<&CatalogItem> {
        let stem = drawable_stem_key(drawable_name);
        self.by_drawable_stem
            .get(&stem)
            .map(|idxs| idxs.iter().filter_map(|&i| self.items.get(i)).collect())
            .unwrap_or_default()
    }

    /// Retail wearable states for `drawable_name` from the shop catalog (empty
    /// when absent or single-state without a `0x2758_22c4` self-cull mask).
    pub fn states_for_drawable(&self, drawable_name: &str) -> Vec<&CatalogItemState> {
        let items = self.items_for_drawable(drawable_name);
        let Some(best) = items
            .into_iter()
            .filter(|it| !it.states.is_empty())
            .max_by_key(|it| it.states.len())
        else {
            return Vec::new();
        };
        best.states.iter().collect()
    }

    /// Like [`ShopCatalog::states_for_drawable`], falling back to sibling `_full`
    /// drawables in `archive_drawables` for character-specific garments outside
    /// the master shop catalog.
    pub fn states_for_drawable_with_fallback<I, S>(
        &self,
        drawable_name: &str,
        archive_drawables: I,
    ) -> Vec<CatalogItemState>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let cat = self.states_for_drawable(drawable_name);
        if cat.len() >= 2 {
            return cat.into_iter().cloned().collect();
        }
        let sibs = sibling_drawable_states(drawable_name, archive_drawables);
        if sibs.len() >= 2 {
            return sibs;
        }
        cat.into_iter().cloned().collect()
    }

    /// Lookup one catalog item by its `id_hash`.
    pub fn get(&self, id_hash: u32) -> Option<&CatalogItem> {
        self.by_id.get(&id_hash).and_then(|&i| self.items.get(i))
    }

    /// Lookup one catalog item by hex string (with or without `0x`/`0X` prefix)
    /// or decimal `u32` string.
    pub fn get_by_str(&self, id: &str) -> Option<&CatalogItem> {
        let trimmed = id.trim();
        if let Some(h) = parse_hex_id(trimmed) {
            if let Some(hit) = self.get(h) {
                return Some(hit);
            }
        }
        if let Ok(dec) = trimmed.parse::<u32>() {
            if let Some(hit) = self.get(dec) {
                return Some(hit);
            }
        }
        None
    }

    /// Best human-readable display name for a `packs.rpf` drawable (or its
    /// `_full` / `_cull_NN` twin), preferring localized Barbershop / Clothing
    /// text-table labels (`label_hash.is_some()`).
    pub fn display_name_for_drawable(&self, drawable_name: &str) -> Option<&str> {
        let items = self.items_for_drawable(drawable_name);
        if items.is_empty() {
            return None;
        }
        let best = items
            .iter()
            .filter(|it| !it.label.is_empty() && !it.label.starts_with("Item 0x"))
            .min_by_key(|it| {
                let loc_rank = if it.label_hash.is_some() { 0u8 } else { 1u8 };
                let kind_rank = match it.kind {
                    CatalogKind::Barbershop => 0u8,
                    CatalogKind::Clothing => 1u8,
                    CatalogKind::Tattoo => 2u8,
                };
                let stocked_rank = if !it.shop_types.is_empty() || !it.stores.is_empty() { 0u8 } else { 1u8 };
                (loc_rank, kind_rank, stocked_rank, it.label.len(), it.id_hash)
            })?;
        // Only return when localized (or a barbershop item with a real label)
        // so raw drawable-stem fallbacks don't clutter UI badges unnecessarily.
        (best.label_hash.is_some()).then_some(best.label.as_str())
    }

    /// Localized display name for a catalog item by hex id (with or without `0x`).
    pub fn display_name_for_item(&self, item_id: &str) -> Option<&str> {
        let it = self.get_by_str(item_id)?;
        (it.label_hash.is_some() && !it.label.is_empty()).then_some(it.label.as_str())
    }

    /// Find Barbershop catalog items (`CatalogKind::Barbershop`) matching an
    /// in-game display name, drawable name, hex id, substring, or case-insensitive
    /// regex. Exact matches take precedence over substring/regex matches.
    pub fn find_barbershop_by_name_or_regex(&self, query: &str) -> Vec<&CatalogItem> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let ql = q.to_ascii_lowercase();
        let qhex = ql.strip_prefix("0x").unwrap_or(&ql);
        let q_id = parse_hex_id(q);

        let barber: Vec<&CatalogItem> = self
            .items
            .iter()
            .filter(|it| it.kind == CatalogKind::Barbershop)
            .collect();

        // 1. Exact id, label, or drawable match
        let exact: Vec<&CatalogItem> = barber
            .iter()
            .copied()
            .filter(|it| {
                q_id.is_some_and(|h| it.id_hash == h)
                    || it.id == qhex
                    || it.label.eq_ignore_ascii_case(q)
                    || it.drawable.as_deref().is_some_and(|d| {
                        d.eq_ignore_ascii_case(q) || drawable_stem_key(d) == drawable_stem_key(q)
                    })
            })
            .collect();
        if !exact.is_empty() {
            return exact;
        }

        // 2. Case-insensitive regex (or substring fallback if query isn't valid regex)
        let re = regex::RegexBuilder::new(q).case_insensitive(true).build().ok();
        let mut hits: Vec<&CatalogItem> = barber
            .into_iter()
            .filter(|it| {
                let sub_hit = it.label.to_ascii_lowercase().contains(&ql)
                    || it.id.contains(qhex)
                    || it.label_hash.as_deref().is_some_and(|lh| lh.contains(qhex))
                    || it.drawable.as_deref().is_some_and(|d| d.to_ascii_lowercase().contains(&ql))
                    || it.slot.to_ascii_lowercase().contains(&ql)
                    || it.category.as_deref().is_some_and(|c| c.to_ascii_lowercase().contains(&ql));
                let re_hit = re.as_ref().is_some_and(|r| {
                    r.is_match(&it.label)
                        || it.drawable.as_deref().is_some_and(|d| r.is_match(d))
                });
                sub_hit || re_hit
            })
            .collect();
        // Prefer localized matches and shorter names first
        hits.sort_by_key(|it| (it.label_hash.is_none(), it.label.len(), it.id_hash));
        hits
    }

    /// Localized Barbershop dye name for a `hair_tables.json` colour-set hash, if known.
    pub fn hair_dye_label_for_colour_set(&self, colour_set_hash: u32) -> Option<&str> {
        let hex = format!("{colour_set_hash:08x}");
        self.hair_dyes
            .iter()
            .filter(|d| d.colour_set == hex && !d.label.is_empty())
            .min_by_key(|d| (d.label_hash.is_none(), d.category != "864b03ae", d.id_hash))
            .map(|d| d.label.as_str())
    }

    /// Store / shop-type provenance entries for a single catalog item.
    pub fn sold_in_item(&self, item: &CatalogItem) -> Vec<SoldInEntry> {
        let mut out = Vec::new();
        let cat = item.menu_categories.first().cloned();
        let mut covered_types: HashSet<u32> = HashSet::new();
        for &si in &item.stores {
            let Some(st) = self.stores.get(si as usize) else { continue };
            let stype = self.shop_types.get(st.shop_type_index as usize);
            covered_types.insert(st.shop_type_index);
            out.push(SoldInEntry {
                shop_type: stype.map(|t| t.label.clone()).unwrap_or_else(|| format!("Shop Type 0x{:08x}", st.shop_type_hash)),
                shop_type_hash: format!("{:08x}", st.shop_type_hash),
                store: Some(st.label.clone()),
                store_hash: Some(st.hash_hex.clone()),
                menu_category: cat.clone(),
                price: item.price,
            });
        }
        for &ti in &item.shop_types {
            if covered_types.contains(&ti) {
                continue;
            }
            let Some(t) = self.shop_types.get(ti as usize) else { continue };
            out.push(SoldInEntry {
                shop_type: t.label.clone(),
                shop_type_hash: t.hash_hex.clone(),
                store: None,
                store_hash: None,
                menu_category: cat.clone(),
                price: item.price,
            });
        }
        out
    }

    /// Deduplicated `"Sold in ..."` provenance entries across all catalog items
    /// sharing `drawable_name` (or its `_full` / `_cull_NN` twin).
    pub fn sold_in_drawable(&self, drawable_name: &str) -> Vec<SoldInEntry> {
        let mut seen: HashSet<(String, Option<String>)> = HashSet::new();
        let mut out: Vec<SoldInEntry> = Vec::new();
        for it in self.items_for_drawable(drawable_name) {
            for e in self.sold_in_item(it) {
                let key = (e.shop_type_hash.clone(), e.store_hash.clone());
                if seen.insert(key) {
                    out.push(e);
                }
            }
        }
        out.sort_by(|a, b| {
            a.shop_type
                .cmp(&b.shop_type)
                .then_with(|| a.store.cmp(&b.store))
                .then_with(|| a.price.cmp(&b.price))
        });
        out
    }

    /// Filter items by mode, shop type, store, slot, fit, and free-text query.
    pub fn filter(&self, q: &ShopQuery<'_>) -> Vec<&CatalogItem> {
        let stype_idx = q.shop_type.and_then(|s| self.resolve_shop_type_index(s));
        let store_idx = q.store.and_then(|s| self.resolve_store_index(s));
        if q.shop_type.is_some() && stype_idx.is_none() {
            return Vec::new();
        }
        if q.store.is_some() && store_idx.is_none() {
            return Vec::new();
        }
        let slot_low = q.slot.map(|s| s.trim().to_ascii_lowercase());
        let fit_low = q.fit.map(|s| s.trim().to_ascii_lowercase());
        let search_low = q.search.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let search_tokens: Vec<(&str, &str, Option<u32>, Option<u32>)> = search_low
            .as_deref()
            .map(|s| {
                s.split_ascii_whitespace()
                    .map(|tok| {
                        let tok_hex = tok.strip_prefix("0x").unwrap_or(tok);
                        (tok, tok_hex, parse_hex_id(tok), tok.parse::<u32>().ok())
                    })
                    .collect()
            })
            .unwrap_or_default();

        self.items
            .iter()
            .filter(|it| {
                if let Some(k) = q.kind {
                    if it.kind != k {
                        return false;
                    }
                }
                if let Some(ti) = stype_idx {
                    if !it.shop_types.contains(&ti) {
                        return false;
                    }
                }
                if let Some(si) = store_idx {
                    if !it.stores.contains(&si) {
                        return false;
                    }
                }
                if let Some(ref sl) = slot_low {
                    if it.slot.to_ascii_lowercase() != *sl
                        && it.category.as_deref().is_none_or(|c| c.to_ascii_lowercase() != *sl)
                    {
                        return false;
                    }
                }
                if let Some(ref fl) = fit_low {
                    if is_body_fit_code(fl) {
                        let gender = if fl.starts_with('f') { "female" } else { "male" };
                        let ok = match it.drawable.as_deref().and_then(drawable_fit_token) {
                            Some(ref df) => df == fl,
                            None => it.fit == "unisex" || it.fit == gender,
                        };
                        if !ok {
                            return false;
                        }
                    } else {
                        let want = match fl.as_str() {
                            "f" | "female" => "female",
                            "m" | "male" => "male",
                            "u" | "unisex" => "unisex",
                            other => other,
                        };
                        if it.fit != want {
                            return false;
                        }
                    }
                }
                if !search_tokens.is_empty() {
                    let label_low = it.label.to_ascii_lowercase();
                    let dr_low = it.drawable.as_deref().map(str::to_ascii_lowercase);
                    let cat_low = it.category.as_deref().map(str::to_ascii_lowercase);
                    let slot_l = it.slot.to_ascii_lowercase();
                    let col_low = it
                        .styling
                        .as_ref()
                        .and_then(|st| st.colour_tag.as_deref())
                        .map(str::to_ascii_lowercase);
                    let hit = search_tokens.iter().all(|&(tok, tok_hex, tok_hex_u32, tok_dec_u32)| {
                        label_low.contains(tok)
                            || it.id.contains(tok_hex)
                            || tok_hex_u32.is_some_and(|h| it.id_hash == h)
                            || tok_dec_u32.is_some_and(|h| it.id_hash == h)
                            || it.label_hash.as_deref().is_some_and(|lh| lh.contains(tok_hex))
                            || dr_low.as_deref().is_some_and(|d| d.contains(tok))
                            || cat_low.as_deref().is_some_and(|c| c.contains(tok))
                            || slot_l.contains(tok)
                            || it.menu_categories.iter().any(|m| m.to_ascii_lowercase().contains(tok))
                            || col_low.as_deref().is_some_and(|c| c.contains(tok))
                            || it.styling.as_ref().is_some_and(|st| {
                                st.preset.as_deref().is_some_and(|p| p.contains(tok_hex))
                                    || st.hair_preset.as_deref().is_some_and(|p| p.contains(tok_hex))
                                    || st.hair_colour_set.as_deref().is_some_and(|p| p.contains(tok_hex))
                                    || st.decorations.iter().any(|d| d.contains(tok_hex))
                            })
                            || it.states.iter().any(|s| {
                                s.label.to_ascii_lowercase().contains(tok)
                                    || s.drawable.to_ascii_lowercase().contains(tok)
                                    || s.state_id.contains(tok_hex)
                            })
                    });
                    if !hit {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    fn resolve_shop_type_index(&self, query: &str) -> Option<u32> {
        let ql = query.trim().to_ascii_lowercase();
        let qhex = ql.strip_prefix("0x").unwrap_or(&ql);
        if let Some(i) = self
            .shop_types
            .iter()
            .position(|t| t.hash_hex == qhex || t.label.eq_ignore_ascii_case(&ql))
        {
            return Some(i as u32);
        }
        let h = joaat(&ql);
        if let Some(i) = self.shop_types.iter().position(|t| t.hash == h) {
            return Some(i as u32);
        }
        self.shop_types
            .iter()
            .position(|t| t.label.to_ascii_lowercase().contains(&ql))
            .map(|i| i as u32)
    }

    fn resolve_store_index(&self, query: &str) -> Option<u32> {
        let ql = query.trim().to_ascii_lowercase();
        let qhex = ql.strip_prefix("0x").unwrap_or(&ql);
        if let Some(i) = self
            .stores
            .iter()
            .position(|s| s.hash_hex == qhex || s.label.eq_ignore_ascii_case(&ql))
        {
            return Some(i as u32);
        }
        let h = joaat(&ql);
        if let Some(i) = self.stores.iter().position(|s| s.hash == h) {
            return Some(i as u32);
        }
        self.stores
            .iter()
            .position(|s| s.label.to_ascii_lowercase().contains(&ql))
            .map(|i| i as u32)
    }
}

/// Process-wide in-memory catalog cache keyed by `(work_dir_gen, work_path)`,
/// separate from `CATALOG_BUILD_LOCK` so `get_if_loaded` never blocks on a
/// background `ShopCatalog::build`.
static CATALOG_CACHE: std::sync::RwLock<Option<(u64, PathBuf, &'static ShopCatalog)>> =
    std::sync::RwLock::new(None);
/// Negative/stale-file sentinel for `get_if_loaded`: remembers `(gen, work, (mtime, len))`
/// when `shops_v1.json` failed to load (e.g. stale `v1` schema) so UI frames
/// short-circuit in O(1) without re-reading the file until it changes on disk.
type CatalogMissEntry = (u64, PathBuf, (Option<std::time::SystemTime>, u64));
static CATALOG_MISS_CACHE: std::sync::RwLock<Option<CatalogMissEntry>> =
    std::sync::RwLock::new(None);
static CATALOG_BUILD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[cfg(test)]
static GET_IF_LOADED_DISK_PROBES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Fast 128-byte header peek for `shops_v1.json`: returns `false` immediately if
/// a leading `"version":N` field is present with `N != VERSION`, avoiding a
/// full multi-MB read/JSON parse on stale caches. Returns `true` when the
/// version matches or if `"version"` is not in the leading 128 bytes (letting
/// full JSON parsing decide).
fn cache_header_version_matches(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 128];
    let Ok(n) = f.read(&mut buf) else {
        return false;
    };
    let Ok(head) = std::str::from_utf8(&buf[..n]) else {
        return true;
    };
    if let Some(pos) = head.find("\"version\"") {
        let rest = head[pos + "\"version\"".len()..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let digits: String = after_colon
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(v) = digits.parse::<u32>() {
                return v == VERSION;
            }
        }
    }
    true
}

fn cached_catalog_read(gen: u64, work: &Path) -> Option<&'static ShopCatalog> {
    let g = CATALOG_CACHE.read().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some((cg, cw, cat)) if *cg == gen && cw.as_path() == work => Some(*cat),
        _ => None,
    }
}

fn cached_catalog_store(gen: u64, work: PathBuf, cat: ShopCatalog) -> &'static ShopCatalog {
    let leaked: &'static ShopCatalog = Box::leak(Box::new(cat));
    {
        let mut g = CATALOG_CACHE.write().unwrap_or_else(|e| e.into_inner());
        *g = Some((gen, work, leaked));
    }
    {
        let mut m = CATALOG_MISS_CACHE.write().unwrap_or_else(|e| e.into_inner());
        *m = None;
    }
    leaked
}

fn cached_miss_matches(gen: u64, work: &Path, sig: (Option<std::time::SystemTime>, u64)) -> bool {
    let g = CATALOG_MISS_CACHE.read().unwrap_or_else(|e| e.into_inner());
    matches!(g.as_ref(), Some((mg, mw, msig)) if *mg == gen && mw.as_path() == work && *msig == sig)
}

fn cached_miss_store(gen: u64, work: PathBuf, sig: (Option<std::time::SystemTime>, u64)) {
    let mut g = CATALOG_MISS_CACHE.write().unwrap_or_else(|e| e.into_inner());
    *g = Some((gen, work, sig));
}

/// Unique single-slot `(diffusetex, bumptex)` map for `packs.rpf` drawables,
/// built lazily from `texture_users.jsonl.gz` to mirror `wardrobe.rs` texture
/// remap resolution (`if let [old] = own[..]`).
struct DrawableSlotMap {
    by_exact: HashMap<String, (Option<u64>, Option<u64>)>,
    by_stem: HashMap<String, (Option<u64>, Option<u64>)>,
}

impl DrawableSlotMap {
    fn from_tex_users(tu: &crate::texusers::TexUsers) -> Self {
        let mut model_mats: HashMap<String, Vec<u32>> = HashMap::new();
        for (mi, ms) in tu.material_models.iter().enumerate() {
            for &m in ms {
                let (id, name) = &tu.models[m as usize];
                if id.starts_with("packs.rpf@") && !name.is_empty() {
                    model_mats.entry(name.to_ascii_lowercase()).or_default().push(mi as u32);
                }
            }
        }
        let unique_slot = |mats: &[u32], slot_name: &str, slot_hash: &str| -> Option<u64> {
            let mut own: Vec<u64> = mats
                .iter()
                .flat_map(|&mi| {
                    tu.materials[mi as usize]
                        .slots
                        .iter()
                        .filter(|(s, _)| s == slot_name || s == slot_hash)
                        .map(|&(_, h)| h)
                })
                .filter(|&h| h != 0)
                .collect();
            own.sort_unstable();
            own.dedup();
            (own.len() == 1).then(|| own[0])
        };
        let mut by_exact: HashMap<String, (Option<u64>, Option<u64>)> = HashMap::with_capacity(model_mats.len());
        let mut by_stem: HashMap<String, (Option<u64>, Option<u64>)> = HashMap::with_capacity(model_mats.len());
        for (name, mats) in model_mats {
            let slots = (
                unique_slot(&mats, "diffusetex", "c8e8c282"),
                unique_slot(&mats, "bumptex", "1e77bf4c"),
            );
            if slots.0.is_none() && slots.1.is_none() {
                continue;
            }
            let stem = drawable_stem_key(&name);
            let is_full = name.ends_with("_full");
            by_exact.insert(name, slots);
            if !stem.is_empty() {
                if is_full {
                    by_stem.insert(stem, slots);
                } else {
                    by_stem.entry(stem).or_insert(slots);
                }
            }
        }
        Self { by_exact, by_stem }
    }

    fn lookup(&self, drawable_name: &str) -> (Option<u64>, Option<u64>) {
        let low = drawable_name.trim().to_ascii_lowercase();
        if let Some(&hit) = self.by_exact.get(&low) {
            return hit;
        }
        let stem = drawable_stem_key(&low);
        self.by_stem.get(&stem).copied().unwrap_or((None, None))
    }
}

/// Compute `(old_hash, new_hash)` texture remaps from an item's `skins`
/// `(albedo_hex, normal_hex)` list against a drawable's single bound
/// `diffusetex` / `bumptex` texture hashes (`wardrobe.rs` parity).
///
/// Mirrors `wardrobe::set_textures`: takes the first entry in `skins` with a
/// non-zero albedo or normal override and emits a remap whenever the drawable
/// binds a single unique texture in that slot that differs from the override
/// (skipping zero or placeholder overrides).
pub fn resolve_tex_remap_from_slots(
    skins: &[(String, String)],
    bound_diffuse: Option<u64>,
    bound_bump: Option<u64>,
) -> Vec<(u64, u64)> {
    let first = skins.iter().find_map(|(a, n)| {
        let alb = u64::from_str_radix(a, 16).unwrap_or(0);
        let nrm = u64::from_str_radix(n, 16).unwrap_or(0);
        (alb != 0 || nrm != 0).then_some((alb, nrm))
    });
    let Some((alb, nrm)) = first else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if alb != 0 && !crate::clothskin::is_placeholder_albedo(alb) {
        if let Some(old) = bound_diffuse.filter(|&h| h != 0 && h != alb) {
            out.push((old, alb));
        }
    }
    if nrm != 0 && !crate::clothskin::is_placeholder_normal(nrm) {
        if let Some(old) = bound_bump.filter(|&h| h != 0 && h != nrm) {
            out.push((old, nrm));
        }
    }
    out
}

/// Look up a `packs.rpf` drawable's unique bound `(diffusetex, bumptex)` hashes
/// from `<work>/index/texture_users.jsonl.gz` (cached per work directory).
pub fn bound_drawable_slots(work: &Path, drawable_name: &str) -> (Option<u64>, Option<u64>) {
    static SLOTS_CACHE: std::sync::RwLock<Option<(u64, PathBuf, &'static DrawableSlotMap)>> =
        std::sync::RwLock::new(None);
    static SLOTS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if work.as_os_str().is_empty() || drawable_name.trim().is_empty() {
        return (None, None);
    }
    let gen = crate::names::work_dir_gen();
    {
        let g = SLOTS_CACHE.read().unwrap_or_else(|e| e.into_inner());
        if let Some((cg, cw, map)) = g.as_ref() {
            if *cg == gen && cw.as_path() == work {
                return map.lookup(drawable_name);
            }
        }
    }
    let _guard = SLOTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    {
        let g = SLOTS_CACHE.read().unwrap_or_else(|e| e.into_inner());
        if let Some((cg, cw, map)) = g.as_ref() {
            if *cg == gen && cw.as_path() == work {
                return map.lookup(drawable_name);
            }
        }
    }
    let Ok(tu) = crate::pedlook::tex_users(work) else {
        return (None, None);
    };
    let leaked: &'static DrawableSlotMap = Box::leak(Box::new(DrawableSlotMap::from_tex_users(tu)));
    {
        let mut g = SLOTS_CACHE.write().unwrap_or_else(|e| e.into_inner());
        *g = Some((gen, work.to_path_buf(), leaked));
    }
    leaked.lookup(drawable_name)
}

/// Resolve `(old_hash, new_hash)` texture remaps for a catalog item's `skins`
/// against `drawable_name`'s bound `diffusetex`/`bumptex` slots.
pub fn resolve_drawable_tex_remap(
    work: &Path,
    drawable_name: &str,
    skins: &[(String, String)],
) -> Vec<(u64, u64)> {
    if skins.is_empty() {
        return Vec::new();
    }
    let (bound_diffuse, bound_bump) = bound_drawable_slots(work, drawable_name);
    resolve_tex_remap_from_slots(skins, bound_diffuse, bound_bump)
}

/// Hex-formatted variant of [`resolve_drawable_tex_remap`] (`LookPart::tex_remap`).
pub fn resolve_drawable_tex_remap_hex(
    work: &Path,
    drawable_name: &str,
    skins: &[(String, String)],
) -> Vec<(String, String)> {
    resolve_drawable_tex_remap(work, drawable_name, skins)
        .into_iter()
        .map(|(old, new)| (format!("{old:016x}"), format!("{new:016x}")))
        .collect()
}

/// Normalize a drawable query/name to its `_full`/`_cull_NN`/`_undertshirt`-stripped lowercase stem.
pub(crate) fn drawable_stem_key(name: &str) -> String {
    let mut s = name.trim().to_ascii_lowercase();
    if let Some((_, tail)) = s.rsplit_once('#') {
        s = tail.to_string();
    }
    if let Some((_, tail)) = s.rsplit_once('/') {
        s = tail.to_string();
    }
    if let Some((_, tail)) = s.rsplit_once('\\') {
        s = tail.to_string();
    }
    if let Some(base) = s.strip_suffix(".dr") {
        s = base.to_string();
    }
    if let Some(base) = s.strip_suffix("_full") {
        return base.to_string();
    }
    if let Some(base) = s.strip_suffix("_undertshirt") {
        return base.to_string();
    }
    if let Some((base, tail)) = s.rsplit_once("_cull_") {
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            return base.to_string();
        }
    }
    s
}

// ---------------------------------------------------------------------------
// Generic PSO binary readers (zero hardcoded byte offsets)
// ---------------------------------------------------------------------------

fn le16(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2).map_or(0, |b| u16::from_le_bytes(b.try_into().unwrap()))
}
fn le32(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}
fn le64(d: &[u8], o: usize) -> u64 {
    d.get(o..o + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()))
}

fn find_member<'a>(sd: &'a StructDef, hash: u32, field_label: Option<&str>) -> Option<&'a Member> {
    sd.members.iter().find(|m| {
        m.hash == hash
            || field_label.is_some_and(|lbl| meta7a::field_name(m.hash).eq_ignore_ascii_case(lbl))
    })
}

fn read_u32_member(d: &[u8], base: usize, m: &Member) -> u32 {
    let p = base + m.off as usize;
    match m.ty {
        0x11 => d.get(p).copied().unwrap_or(0) as u32,
        0x12 => d.get(p).map_or(0, |&b| b as i8 as i32 as u32),
        0x13 => le16(d, p) as u32,
        _ => le32(d, p),
    }
}

fn read_u8_member(d: &[u8], base: usize, m: &Member, default: u8) -> u8 {
    let p = base + m.off as usize;
    if p >= d.len() {
        return default;
    }
    match m.ty {
        0x11 => d[p],
        0x13 => le16(d, p).min(255) as u8,
        _ => le32(d, p).min(255) as u8,
    }
}

fn resolve_pool_ptr(p: &Pso, ptr: u64) -> Option<(u32, usize)> {
    let blk = (ptr & 0xF_FFFF) as usize;
    let off = (ptr >> 20) as usize;
    let &(hash, len, base) = p.blocks.get(blk.checked_sub(1)?)?;
    (base != usize::MAX && off <= len as usize).then_some((hash, base + off))
}

/// Read an `0x52` (`{ptr: u64, count: u16, cap: u16}`) or `0x5c` (`{count: u32, cap: u32, ptr: u64}`)
/// PSO array: returns `(count, first_elem_byte_off, elem_member)`.
fn read_array<'a>(p: &'a Pso, sd: &'a StructDef, m: &Member, base: usize) -> Option<(usize, usize, &'a Member)> {
    let d = &p.res.sys;
    let at = base + m.off as usize;
    let (count, ptr) = match m.ty {
        0x52 => (le16(d, at + 8) as usize, le64(d, at)),
        0x5c => (le32(d, at) as usize, le64(d, at + 8)),
        _ => return None,
    };
    let el = sd.members.get(m.reference as usize)?;
    if count == 0 {
        return Some((0, 0, el));
    }
    let (_, arr_base) = resolve_pool_ptr(p, ptr)?;
    Some((count, arr_base, el))
}

fn pso_elem_size(p: &Pso, el: &Member) -> usize {
    match el.ty {
        0x01 | 0x10 | 0x11 | 0x60 => 1,
        0x12 | 0x13 | 0x20 | 0x61 => 2,
        0x14 | 0x15 | 0x21 | 0x4a | 0x4d | 0x62 | 0x65 => 4,
        0x07 | 0x08 | 0x16 | 0x17 | 0x30 | 0x42 | 0x4f => 8,
        0x44 | 0x52 | 0x5c => 16,
        0x05 => p.structs.get(&el.extra).map_or(0, |s| s.size as usize),
        _ => 0,
    }
}

/// Resolve a PSO map/array member (`0x71`, `0x73`, `0x52`, `0x5c`) of
/// `{Key, Item}` entry structs into `(entry_struct_hash, base_offset, count)`.
fn read_map_entries<'a>(p: &'a Pso, sd: &'a StructDef, m: &Member, base: usize) -> Option<(u32, usize, usize)> {
    let d = &p.res.sys;
    match m.ty {
        0x71 => {
            let at = base + m.off as usize;
            let cnt = le16(d, at + 16) as usize;
            resolve_pool_ptr(p, le64(d, at + 8)).map(|(h, b)| (h, b, cnt))
        }
        0x73 => {
            let at = base + m.off as usize;
            let cap = le32(d, at) as usize;
            let cnt = le32(d, at + 4) as usize;
            if cnt == 0 || cap > 200_000 {
                return None;
            }
            resolve_pool_ptr(p, le64(d, at + 8)).map(|(h, b)| (h, b, cap))
        }
        0x52 | 0x5c => read_array(p, sd, m, base)
            .filter(|(_, _, el)| el.ty == 0x05)
            .map(|(cnt, b, el)| (el.extra, b, cnt)),
        _ => None,
    }
}

/// Read a PSO bitset member (`0x63`, `0x64`, `0x65`, `0x68`) as a lowercase hex
/// string (highest byte first, matching `meta7a` / `wardrobe::mask_has`).
fn read_bitset_hex(d: &[u8], base: usize, m: &Member) -> Option<String> {
    let wb = match m.ty {
        0x63 => 1,
        0x64 => 2,
        0x65 => 4,
        0x68 => 8,
        _ => return None,
    };
    let bits = if m.reference == 0 { 256 } else { m.reference as usize };
    let words = bits.div_ceil(wb * 8).clamp(1, 64);
    let p = base + m.off as usize;
    let bytes = d.get(p..p + words * wb)?;
    Some(bytes.iter().rev().map(|b| format!("{b:02x}")).collect())
}

// ---------------------------------------------------------------------------
// Raw parsed Tier A wardrobe catalog items
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RawWardrobeState {
    state_name: u32,
    asset_guid: u64,
    albedo: u64,
    normal: u64,
    colour: Option<[u8; 4]>,
    layer: u32,
    hides: Vec<(u32, String)>,
    hides_sub: Vec<(u32, u32, String)>,
    rig_presets: Vec<u32>,
    rig_asset_guids: Vec<u64>,
}

#[derive(Debug, Clone)]
struct RawWardrobeItem {
    id: u32,
    parent: u32,
    category: u32,
    preset: u32,
    palette: u32,
    tints: [u8; 3],
    tags: Vec<(u32, Vec<u32>)>,
    asset_guid: u64,
    albedo: u64,
    normal: u64,
    colour: Option<[u8; 4]>,
    layer: u32,
    hides: Vec<(u32, String)>,
    hides_sub: Vec<(u32, u32, String)>,
    rig_presets: Vec<u32>,
    rig_asset_guids: Vec<u64>,
    raw_states: Vec<RawWardrobeState>,
}

/// Parse every `f795e8ba` wardrobe item from a decoded PSO (used for the master
/// wardrobe catalog in `packs.rpf` and directly unit-tested on synthetic PSOs).
fn parse_wardrobe_catalog_pso(p: &Pso) -> Vec<RawWardrobeItem> {
    let Some(sd) = p.structs.get(&hashes::WARDROBE_ITEM) else {
        return Vec::new();
    };
    let d = &p.res.sys;
    let m_id = find_member(sd, hashes::ITEM_ID, Some("KitName"));
    let m_parent = find_member(sd, hashes::ITEM_PARENT, Some("TemplateName"));
    let m_cat = find_member(sd, 0, Some("Category"));
    let m_preset = find_member(sd, hashes::ITEM_PRESET, Some("GarmentPreset"));
    let m_pal = find_member(sd, hashes::ITEM_PALETTE, Some("Palette"));
    let m_t0 = find_member(sd, hashes::ITEM_TINT0, Some("Tint0"));
    let m_t1 = find_member(sd, hashes::ITEM_TINT1, Some("Tint1"));
    let m_t2 = find_member(sd, hashes::ITEM_TINT2, Some("Tint2"));
    let m_tags = find_member(sd, hashes::ITEM_TAGS, Some("PropertyTags"));
    let m_states = find_member(sd, hashes::ITEM_STATES, Some("States"));

    let mut out = Vec::new();
    for off in p.meta().objects(hashes::WARDROBE_ITEM) {
        let id = m_id.map_or(0, |m| read_u32_member(d, off, m));
        if id == 0 {
            continue;
        }
        let parent = m_parent.map_or(0, |m| read_u32_member(d, off, m));
        let category = m_cat.map_or(0, |m| read_u32_member(d, off, m));
        let preset = m_preset.map_or(0, |m| read_u32_member(d, off, m));
        let palette = m_pal.map_or(0, |m| read_u32_member(d, off, m));
        let tints = [
            m_t0.map_or(255, |m| read_u8_member(d, off, m, 255)),
            m_t1.map_or(255, |m| read_u8_member(d, off, m, 255)),
            m_t2.map_or(255, |m| read_u8_member(d, off, m, 255)),
        ];

        // PropertyTags map/array (`0x71` meta map, `0x73` open-addressed PSO map,
        // or `0x52`/`0x5c` array of `{Key (6098a50e), Item (063fa3f2)}`)
        let mut tags = Vec::new();
        if let Some(mt) = m_tags {
            if let Some((ehash, arr_base, cnt)) = read_map_entries(p, sd, mt, off) {
                if let Some(tsd) = p.structs.get(&ehash) {
                    let esz = tsd.size as usize;
                    let mk = find_member(tsd, hashes::MAP_KEY_FIELD, Some("Key"));
                    let mi = find_member(tsd, hashes::MAP_ITEM_FIELD, Some("Item"));
                    if esz > 0 {
                        for i in 0..cnt {
                            let eo = arr_base + i * esz;
                            if eo + esz > d.len() {
                                break;
                            }
                            let k = mk.map_or(0, |m| read_u32_member(d, eo, m));
                            if k == 0 {
                                continue;
                            }
                            let mut vals = Vec::new();
                            if let Some(mi_m) = mi {
                                if let Some((vcnt, vbase, vel)) = read_array(p, tsd, mi_m, eo) {
                                    let vsz = pso_elem_size(p, vel);
                                    if vsz == 4 {
                                        for j in 0..vcnt {
                                            vals.push(le32(d, vbase + j * 4));
                                        }
                                    }
                                }
                            }
                            if !vals.is_empty() {
                                tags.push((k, vals));
                            }
                        }
                    }
                }
            }
        }

        // States array -> parse every state entry (`0..cnt`) so alternate garment
        // states (tucked/untucked, open/half/closed, rolled sleeves, hood up/down,
        // cap forwards/backwards, etc.) retain their exact drawable GUID, layer,
        // hide masks, and accessory rig metadata.
        let mut raw_states: Vec<RawWardrobeState> = Vec::new();
        if let Some(ms) = m_states {
            if let Some((cnt, arr_base, el)) = read_array(p, sd, ms, off) {
                let esz = pso_elem_size(p, el);
                if esz > 0 && el.ty == 0x05 {
                    if let Some(ssd) = p.structs.get(&el.extra) {
                        let m_sname = find_member(ssd, joaat("StateName"), Some("StateName"));
                        let m_asset = find_member(ssd, hashes::STATE_ASSET, Some("Asset"));
                        let m_col = find_member(ssd, hashes::STATE_COLOUR, None);
                        let m_layer = find_member(ssd, hashes::STATE_LAYER, None);
                        let m_hides = find_member(ssd, hashes::STATE_HIDES, None);
                        let m_hides_sub = find_member(ssd, hashes::STATE_HIDES_SUB, None);
                        let m_stags = find_member(ssd, hashes::STATE_PROP_TAGS, Some("PropertyTags"));
                        for i in 0..cnt {
                            let so = arr_base + i * esz;
                            if so + esz > d.len() {
                                break;
                            }
                            let state_name = m_sname.map_or(0, |m| read_u32_member(d, so, m));
                            let layer = m_layer.map_or(0, |m| read_u32_member(d, so, m));
                            let colour = m_col.and_then(|mc| {
                                let c = read_u32_member(d, so, mc);
                                (c != 0).then(|| c.to_be_bytes())
                            });
                            let mut hides: Vec<(u32, String)> = Vec::new();
                            if let Some(mh) = m_hides {
                                if let Some((ehash, hbase, hcnt)) = read_map_entries(p, ssd, mh, so) {
                                    if let Some(hsd) = p.structs.get(&ehash) {
                                        let hsz = hsd.size as usize;
                                        let mk = find_member(hsd, hashes::MAP_KEY_FIELD, Some("Key"));
                                        let mi = find_member(hsd, hashes::MAP_ITEM_FIELD, Some("Item"));
                                        if hsz > 0 {
                                            for j in 0..hcnt {
                                                let eo = hbase + j * hsz;
                                                if eo + hsz > d.len() {
                                                    break;
                                                }
                                                let k = mk.map_or(0, |m| read_u32_member(d, eo, m));
                                                if k == 0 {
                                                    continue;
                                                }
                                                if let Some(mask) = mi.and_then(|m| read_bitset_hex(d, eo, m)) {
                                                    hides.push((k, mask));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            let mut hides_sub: Vec<(u32, u32, String)> = Vec::new();
                            if let Some(mhs) = m_hides_sub {
                                if let Some((ehash, hbase, hcnt)) = read_map_entries(p, ssd, mhs, so) {
                                    if let Some(hsd) = p.structs.get(&ehash) {
                                        let hsz = hsd.size as usize;
                                        let mk = find_member(hsd, hashes::MAP_KEY_FIELD, Some("Key"));
                                        let mi = find_member(hsd, hashes::MAP_ITEM_FIELD, Some("Item"));
                                        if hsz > 0 {
                                            for j in 0..hcnt {
                                                let eo = hbase + j * hsz;
                                                if eo + hsz > d.len() {
                                                    break;
                                                }
                                                let layer_k = mk.map_or(0, |m| read_u32_member(d, eo, m));
                                                if layer_k == 0 {
                                                    continue;
                                                }
                                                if let Some(mi_m) = mi {
                                                    if let Some((ihash, ibase, icnt)) = read_map_entries(p, hsd, mi_m, eo) {
                                                        if let Some(isd) = p.structs.get(&ihash) {
                                                            let isz = isd.size as usize;
                                                            let imk = find_member(isd, hashes::MAP_KEY_FIELD, Some("Key"));
                                                            let imi = find_member(isd, hashes::MAP_ITEM_FIELD, Some("Item"));
                                                            if isz > 0 {
                                                                for l in 0..icnt {
                                                                    let ieo = ibase + l * isz;
                                                                    if ieo + isz > d.len() {
                                                                        break;
                                                                    }
                                                                    let lod_k = imk.map_or(0, |m| read_u32_member(d, ieo, m));
                                                                    if lod_k == 0 {
                                                                        continue;
                                                                    }
                                                                    if let Some(mask) = imi.and_then(|m| read_bitset_hex(d, ieo, m)) {
                                                                        hides_sub.push((layer_k, lod_k, mask));
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            let mut rig_presets: Vec<u32> = Vec::new();
                            if let Some(mst) = m_stags {
                                if let Some((ehash, tbase, tcnt)) = read_map_entries(p, ssd, mst, so) {
                                    if let Some(tsd) = p.structs.get(&ehash) {
                                        let esz2 = tsd.size as usize;
                                        let mk = find_member(tsd, hashes::MAP_KEY_FIELD, Some("Key"));
                                        let mi = find_member(tsd, hashes::MAP_ITEM_FIELD, Some("Item"));
                                        if esz2 > 0 {
                                            for j in 0..tcnt {
                                                let eo = tbase + j * esz2;
                                                if eo + esz2 > d.len() {
                                                    break;
                                                }
                                                let k = mk.map_or(0, |m| read_u32_member(d, eo, m));
                                                if k != crate::bodyshape::PROP_RIG_PRESETS {
                                                    continue;
                                                }
                                                if let Some(mi_m) = mi {
                                                    if let Some((vcnt, vbase, vel)) = read_array(p, tsd, mi_m, eo) {
                                                        if pso_elem_size(p, vel) == 4 {
                                                            for r in 0..vcnt {
                                                                let h = le32(d, vbase + r * 4);
                                                                if h != 0 && !rig_presets.contains(&h) {
                                                                    rig_presets.push(h);
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            let mut asset_guid = 0u64;
                            let mut albedo = 0u64;
                            let mut normal = 0u64;
                            let mut rig_asset_guids: Vec<u64> = Vec::new();
                            if let Some(ma) = m_asset {
                                let (a_sd_opt, a_off_opt) = if ma.ty == 0x05 {
                                    (p.structs.get(&ma.extra), Some(so + ma.off as usize))
                                } else if ma.ty == 0x07 {
                                    resolve_pool_ptr(p, le64(d, so + ma.off as usize))
                                        .map(|(h, o)| (p.structs.get(&h), Some(o)))
                                        .unwrap_or((None, None))
                                } else {
                                    (None, None)
                                };
                                if let (Some(asd), Some(ao)) = (a_sd_opt, a_off_opt) {
                                    if let Some(md) = find_member(asd, hashes::ASSET_DRAWABLE, Some("Drawable")) {
                                        asset_guid = le64(d, ao + md.off as usize);
                                    }
                                    if let Some(malb) = find_member(asd, hashes::ASSET_ALBEDO, Some("Albedo")) {
                                        let a = le64(d, ao + malb.off as usize);
                                        if a != 0 {
                                            albedo = a;
                                            if let Some(mnrm) = find_member(asd, 0, Some("Normal")) {
                                                normal = le64(d, ao + mnrm.off as usize);
                                            }
                                        }
                                    }
                                    if let Some(maux) = find_member(asd, hashes::ASSET_AUX_ASSETS, None) {
                                        if let Some((ehash, abase, acnt)) = read_map_entries(p, asd, maux, ao) {
                                            if let Some(esd) = p.structs.get(&ehash) {
                                                let esz2 = esd.size as usize;
                                                let mk = find_member(esd, hashes::MAP_KEY_FIELD, Some("Key"));
                                                let mi = find_member(esd, hashes::MAP_ITEM_FIELD, Some("Item"));
                                                if esz2 > 0 {
                                                    for j in 0..acnt {
                                                        let eo = abase + j * esz2;
                                                        if eo + esz2 > d.len() {
                                                            break;
                                                        }
                                                        let k = mk.map_or(0, |m| read_u32_member(d, eo, m));
                                                        if k != hashes::ASSET_AUX_DEFORM_KEY {
                                                            continue;
                                                        }
                                                        if let Some(mi_m) = mi {
                                                            let g = match mi_m.ty {
                                                                0x05 => p.structs.get(&mi_m.extra).and_then(|isd| {
                                                                    find_member(isd, hashes::ASSET_NAME_FIELD, Some("AssetName"))
                                                                        .map(|mn| le64(d, eo + mi_m.off as usize + mn.off as usize))
                                                                }).unwrap_or(0),
                                                                0x07 => resolve_pool_ptr(p, le64(d, eo + mi_m.off as usize))
                                                                    .and_then(|(ih, io)| {
                                                                        let isd = p.structs.get(&ih)?;
                                                                        let mn = find_member(isd, hashes::ASSET_NAME_FIELD, Some("AssetName"))?;
                                                                        Some(le64(d, io + mn.off as usize))
                                                                    })
                                                                    .unwrap_or(0),
                                                                0x08 | 0x17 | 0x4f => le64(d, eo + mi_m.off as usize),
                                                                _ => 0,
                                                            };
                                                            if g != 0 && !rig_asset_guids.contains(&g) {
                                                                rig_asset_guids.push(g);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            raw_states.push(RawWardrobeState {
                                state_name,
                                asset_guid,
                                albedo,
                                normal,
                                colour,
                                layer,
                                hides,
                                hides_sub,
                                rig_presets,
                                rig_asset_guids,
                            });
                        }
                    }
                }
            }
        }

        let asset_guid = raw_states.iter().find_map(|s| (s.asset_guid != 0).then_some(s.asset_guid)).unwrap_or(0);
        let (albedo, normal) = raw_states
            .iter()
            .find_map(|s| (s.albedo != 0).then_some((s.albedo, s.normal)))
            .unwrap_or((0, 0));
        let colour = raw_states.iter().find_map(|s| s.colour);
        let (layer, hides, hides_sub, rig_presets, rig_asset_guids) = match raw_states.first() {
            Some(s0) => (
                s0.layer,
                s0.hides.clone(),
                s0.hides_sub.clone(),
                s0.rig_presets.clone(),
                s0.rig_asset_guids.clone(),
            ),
            None => (0, Vec::new(), Vec::new(), Vec::new(), Vec::new()),
        };

        out.push(RawWardrobeItem {
            id,
            parent,
            category,
            preset,
            palette,
            tints,
            tags,
            asset_guid,
            albedo,
            normal,
            colour,
            layer,
            hides,
            hides_sub,
            rig_presets,
            rig_asset_guids,
            raw_states,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Raw parsed Tier B shop PSOs (`story000.rpf` TOC)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct RawTierB {
    /// shop_type_hash -> item hashes listed in its base inventory or menus
    shop_type_items: BTreeMap<u32, BTreeSet<u32>>,
    /// (store_hash, shop_type_hash, item_hashes)
    stores: Vec<(u32, u32, Vec<u32>)>,
    /// item_hash -> menu category label hashes (or category ids)
    item_menu_cats: HashMap<u32, Vec<u32>>,
    /// item_hash -> menu item label hash (`2a3854f6.f0dcc7bd`)
    menu_item_labels: HashMap<u32, u32>,
    /// item_hash -> display label hash (`78a842ad.6c42f444`)
    catalog_labels: HashMap<u32, u32>,
    /// item_hash -> price in in-game dollars (`15ab6cf1` -> `1e28ed16` -> `005e3366`)
    prices: HashMap<u32, i32>,
}

fn parse_shop_inventory_pso(p: &Pso, out: &mut RawTierB) -> bool {
    let Some(root_sd) = p.structs.get(&hashes::SHOP_INV_ROOT) else {
        return false;
    };
    let d = &p.res.sys;
    let roots = p.meta().objects(hashes::SHOP_INV_ROOT);
    if roots.is_empty() {
        return false;
    }

    // Helper: read `cd89d43a` item-ref array
    let read_item_refs = |sd: &StructDef, m: &Member, base: usize| -> Vec<u32> {
        let mut ids = Vec::new();
        let Some((cnt, arr_base, el)) = read_array(p, sd, m, base) else {
            return ids;
        };
        let esz = pso_elem_size(p, el);
        let Some(isd) = p.structs.get(&el.extra).or_else(|| p.structs.get(&hashes::SHOP_ITEM_REF)) else {
            return ids;
        };
        let Some(m_id) = find_member(isd, hashes::ITEM_REF_ID, None) else {
            return ids;
        };
        if esz == 0 {
            return ids;
        }
        for i in 0..cnt {
            let id = read_u32_member(d, arr_base + i * esz, m_id);
            if id != 0 {
                ids.push(id);
            }
        }
        ids
    };

    // Helper: read `2a3854f6` menu items array
    let read_menu_items = |sd: &StructDef, m: &Member, base: usize, stype: u32, cat_lbl: Option<u32>, out: &mut RawTierB| {
        let Some((cnt, arr_base, el)) = read_array(p, sd, m, base) else {
            return;
        };
        let esz = pso_elem_size(p, el);
        let Some(msd) = p.structs.get(&el.extra).or_else(|| p.structs.get(&hashes::SHOP_MENU_ITEM)) else {
            return;
        };
        let Some(m_id) = find_member(msd, hashes::COMMON_ID_FIELD, None) else {
            return;
        };
        let m_lbl = find_member(msd, hashes::MENU_ITEM_LABEL_FIELD, None);
        if esz == 0 {
            return;
        }
        for i in 0..cnt {
            let eo = arr_base + i * esz;
            let id = read_u32_member(d, eo, m_id);
            if id == 0 {
                continue;
            }
            out.shop_type_items.entry(stype).or_default().insert(id);
            if let Some(cl) = cat_lbl.filter(|&x| x != 0) {
                let v = out.item_menu_cats.entry(id).or_default();
                if !v.contains(&cl) {
                    v.push(cl);
                }
            }
            if let Some(lbl) = m_lbl.map(|m| read_u32_member(d, eo, m)).filter(|&x| x != 0) {
                out.menu_item_labels.entry(id).or_insert(lbl);
            }
        }
    };

    // Recursive walk of `89140876` category pointers (`0x6074_4126`)
    fn walk_cat(
        p: &Pso,
        cat_off: usize,
        stype: u32,
        depth: u32,
        visited: &mut HashSet<usize>,
        out: &mut RawTierB,
    ) {
        if depth > 12 || !visited.insert(cat_off) {
            return;
        }
        let Some(csd) = p.structs.get(&hashes::SHOP_MENU_CAT) else {
            return;
        };
        let d = &p.res.sys;
        let cat_id = find_member(csd, hashes::COMMON_ID_FIELD, None)
            .map_or(0, |m| read_u32_member(d, cat_off, m));
        let cat_lbl = find_member(csd, hashes::MENU_CAT_LABEL_FIELD, None)
            .map_or(0, |m| read_u32_member(d, cat_off, m));
        let lbl_key = if cat_lbl != 0 { cat_lbl } else { cat_id };

        if let Some(m_items) = find_member(csd, hashes::MENU_ITEMS_FIELD, None) {
            if let Some((cnt, arr_base, el)) = read_array(p, csd, m_items, cat_off) {
                let esz = pso_elem_size(p, el);
                if esz > 0 {
                    if let Some(msd) = p.structs.get(&el.extra).or_else(|| p.structs.get(&hashes::SHOP_MENU_ITEM)) {
                        if let Some(m_id) = find_member(msd, hashes::COMMON_ID_FIELD, None) {
                            let m_lbl = find_member(msd, hashes::MENU_ITEM_LABEL_FIELD, None);
                            for i in 0..cnt {
                                let eo = arr_base + i * esz;
                                let id = read_u32_member(d, eo, m_id);
                                if id == 0 {
                                    continue;
                                }
                                out.shop_type_items.entry(stype).or_default().insert(id);
                                if lbl_key != 0 {
                                    let v = out.item_menu_cats.entry(id).or_default();
                                    if !v.contains(&lbl_key) {
                                        v.push(lbl_key);
                                    }
                                }
                                if let Some(lbl) = m_lbl.map(|m| read_u32_member(d, eo, m)).filter(|&x| x != 0) {
                                    out.menu_item_labels.entry(id).or_insert(lbl);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(m_sub) = find_member(csd, hashes::MENU_CATS_FIELD, None) {
            if let Some((cnt, arr_base, el)) = read_array(p, csd, m_sub, cat_off) {
                let esz = pso_elem_size(p, el);
                if esz == 8 && el.ty == 0x07 {
                    for i in 0..cnt {
                        let ptr = le64(d, arr_base + i * 8);
                        if let Some((_, sub_off)) = resolve_pool_ptr(p, ptr) {
                            walk_cat(p, sub_off, stype, depth + 1, visited, out);
                        }
                    }
                }
            }
        }
    }

    let m_menu_types = find_member(root_sd, hashes::SHOP_MENU_TYPES_FIELD, None);
    let m_type_invs = find_member(root_sd, hashes::SHOP_TYPE_INVS_FIELD, None);
    let m_store_invs = find_member(root_sd, hashes::SHOP_STORE_INVS_FIELD, None);

    for root_off in roots {
        // 1. Menu hierarchies per shop type (`a0fdcba2`)
        if let Some(mm) = m_menu_types {
            if let Some((cnt, arr_base, el)) = read_array(p, root_sd, mm, root_off) {
                let esz = pso_elem_size(p, el);
                if let Some(tsd) = p.structs.get(&el.extra).or_else(|| p.structs.get(&hashes::SHOP_MENU_TYPE)) {
                    let m_st = find_member(tsd, hashes::SHOP_TYPE_HASH_FIELD, None);
                    let m_cats = find_member(tsd, hashes::MENU_CATS_FIELD, None);
                    let m_items = find_member(tsd, hashes::MENU_ITEMS_FIELD, None);
                    if esz > 0 {
                        for i in 0..cnt {
                            let to = arr_base + i * esz;
                            let stype = m_st.map_or(0, |m| read_u32_member(d, to, m));
                            if stype == 0 {
                                continue;
                            }
                            out.shop_type_items.entry(stype).or_default();
                            if let Some(mi) = m_items {
                                read_menu_items(tsd, mi, to, stype, None, out);
                            }
                            if let Some(mc) = m_cats {
                                if let Some((ccnt, cbase, cel)) = read_array(p, tsd, mc, to) {
                                    if cel.ty == 0x07 {
                                        let mut visited = HashSet::new();
                                        for j in 0..ccnt {
                                            let ptr = le64(d, cbase + j * 8);
                                            if let Some((_, coff)) = resolve_pool_ptr(p, ptr) {
                                                walk_cat(p, coff, stype, 0, &mut visited, out);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Shop-type base inventories (`be8eeb8d`)
        if let Some(mt) = m_type_invs {
            if let Some((cnt, arr_base, el)) = read_array(p, root_sd, mt, root_off) {
                let esz = pso_elem_size(p, el);
                if let Some(isd) = p.structs.get(&el.extra).or_else(|| p.structs.get(&hashes::SHOP_TYPE_INV)) {
                    let m_st = find_member(isd, hashes::COMMON_ID_FIELD, None);
                    let m_pri = find_member(isd, hashes::INV_ITEMS_PRIMARY, None);
                    if esz > 0 {
                        for i in 0..cnt {
                            let io = arr_base + i * esz;
                            let stype = m_st.map_or(0, |m| read_u32_member(d, io, m));
                            if stype == 0 {
                                continue;
                            }
                            let entry = out.shop_type_items.entry(stype).or_default();
                            if let Some(mp) = m_pri {
                                entry.extend(read_item_refs(isd, mp, io));
                            }
                        }
                    }
                }
            }
        }

        // 3. Individual store/branch inventories (`792235fd`)
        if let Some(ms) = m_store_invs {
            if let Some((cnt, arr_base, el)) = read_array(p, root_sd, ms, root_off) {
                let esz = pso_elem_size(p, el);
                if let Some(ssd) = p.structs.get(&el.extra).or_else(|| p.structs.get(&hashes::SHOP_STORE_INV)) {
                    let m_id = find_member(ssd, hashes::COMMON_ID_FIELD, None);
                    let m_st = find_member(ssd, hashes::STORE_TYPE_FIELD, None);
                    let m_pri = find_member(ssd, hashes::INV_ITEMS_PRIMARY, None);
                    let m_sec = find_member(ssd, hashes::INV_ITEMS_SECONDARY, None);
                    if esz > 0 {
                        for i in 0..cnt {
                            let so = arr_base + i * esz;
                            let store_id = m_id.map_or(0, |m| read_u32_member(d, so, m));
                            let stype = m_st.map_or(0, |m| read_u32_member(d, so, m));
                            if store_id == 0 || stype == 0 {
                                continue;
                            }
                            let mut items = Vec::new();
                            if let Some(mp) = m_pri {
                                items.extend(read_item_refs(ssd, mp, so));
                            }
                            if let Some(ms2) = m_sec {
                                items.extend(read_item_refs(ssd, ms2, so));
                            }
                            items.sort_unstable();
                            items.dedup();
                            out.shop_type_items.entry(stype).or_default();
                            out.stores.push((store_id, stype, items));
                        }
                    }
                }
            }
        }
    }
    true
}

/// Parse item purchase prices from the cost PSO (`15ab6cf1` -> `1e28ed16` -> `005e3366`).
fn parse_cost_pso(p: &Pso, prices: &mut HashMap<u32, i32>) -> bool {
    let Some(vsd) = p.structs.get(&hashes::COST_VALUE) else {
        return false;
    };
    let Some(rsd) = p.structs.get(&hashes::COST_RECORD) else {
        return false;
    };
    let Some(esd) = p.structs.get(&hashes::COST_ENTRY) else {
        return false;
    };
    let (Some(m_vid), Some(m_recs)) = (
        find_member(vsd, hashes::COMMON_ID_FIELD, None),
        find_member(vsd, hashes::COST_RECORDS_FIELD, None),
    ) else {
        return false;
    };
    let (Some(m_rtype), Some(m_entries)) = (
        find_member(rsd, hashes::COMMON_ID_FIELD, None),
        find_member(rsd, hashes::COST_ENTRIES_FIELD, None),
    ) else {
        return false;
    };
    let Some(m_amt) = find_member(esd, hashes::COST_AMOUNT_FIELD, None) else {
        return false;
    };
    let d = &p.res.sys;

    // `15ab6cf1` values live inline inside map-entry structs (e.g. `0x101`) or
    // directly in their own block; locate every struct that embeds `15ab6cf1`.
    let mut holders: Vec<(u32, usize)> = Vec::new();
    for (&sh, sd) in &p.structs {
        if sh == hashes::COST_VALUE {
            holders.push((sh, 0));
        } else {
            for m in &sd.members {
                if m.ty == 0x05 && m.extra == hashes::COST_VALUE {
                    holders.push((sh, m.off as usize));
                }
            }
        }
    }
    let mut found_any = false;
    for (sh, rel_off) in holders {
        for obj_off in p.meta().objects(sh) {
            let vo = obj_off + rel_off;
            let item_id = read_u32_member(d, vo, m_vid);
            if item_id == 0 {
                continue;
            }
            let Some((rcnt, rbase, rel)) = read_array(p, vsd, m_recs, vo) else {
                continue;
            };
            let rsz = pso_elem_size(p, rel);
            if rsz == 0 {
                continue;
            }
            let mut buy_price: Option<i32> = None;
            let mut fallback_price: Option<i32> = None;
            for i in 0..rcnt {
                let ro = rbase + i * rsz;
                let ctype = read_u32_member(d, ro, m_rtype);
                let Some((ecnt, ebase, eel)) = read_array(p, rsd, m_entries, ro) else {
                    continue;
                };
                let esz = pso_elem_size(p, eel);
                if esz == 0 {
                    continue;
                }
                for j in 0..ecnt {
                    let eo = ebase + j * esz;
                    let amt = read_u32_member(d, eo, m_amt) as i32;
                    if amt > 0 {
                        if ctype == hashes::COST_TYPE_BUY {
                            buy_price = Some(amt);
                            break;
                        } else if fallback_price.is_none() {
                            fallback_price = Some(amt);
                        }
                    }
                }
                if buy_price.is_some() {
                    break;
                }
            }
            if let Some(price) = buy_price.or(fallback_price) {
                prices.entry(item_id).or_insert(price);
                found_any = true;
            }
        }
    }
    found_any
}

/// Parse item display-label hashes from the catalog metadata PSO:
/// 1. `be8d71a3` (`CATALOG_DISPLAY_ENTRY`) -> `c9b8217d` array of `102b3cf2`
///    (`CATALOG_DISPLAY_SLOT`) -> `3165b05d == 0x1e32a1bb` (title slot) ->
///    `33429e55` text-table label hashes (carries localized clothing, barbershop,
///    and tattoo titles).
/// 2. `78a842ad` (`CATALOG_ITEM`) `6c42f444` fallback (and aliasing through
///    `be8d71a3` when `6c42f444` points to a shared display entry).
fn parse_catalog_labels_pso(p: &Pso, labels: &mut HashMap<u32, u32>) -> bool {
    let d = &p.res.sys;
    let mut found_any = false;
    let mut display_entries: HashMap<u32, u32> = HashMap::new();

    // 1. Primary: `be8d71a3` -> `c9b8217d` (`102b3cf2`) -> `33429e55` text hashes
    if let (Some(dsd), Some(ssd)) = (
        p.structs.get(&hashes::CATALOG_DISPLAY_ENTRY),
        p.structs.get(&hashes::CATALOG_DISPLAY_SLOT),
    ) {
        if let (Some(m_id), Some(m_slots), Some(m_stype), Some(m_hashes)) = (
            find_member(dsd, hashes::COMMON_ID_FIELD, None),
            find_member(dsd, hashes::CATALOG_DISPLAY_SLOTS, None),
            find_member(ssd, hashes::STORE_TYPE_FIELD, None),
            find_member(ssd, hashes::CATALOG_DISPLAY_HASHES, None),
        ) {
            let mut holders: Vec<(u32, usize)> = Vec::new();
            for (&sh, sd) in &p.structs {
                if sh == hashes::CATALOG_DISPLAY_ENTRY {
                    holders.push((sh, 0));
                } else {
                    for m in &sd.members {
                        if m.ty == 0x05 && m.extra == hashes::CATALOG_DISPLAY_ENTRY {
                            holders.push((sh, m.off as usize));
                        }
                    }
                }
            }
            for (sh, rel_off) in holders {
                for obj_off in p.meta().objects(sh) {
                    let co = obj_off + rel_off;
                    let id = read_u32_member(d, co, m_id);
                    if id == 0 {
                        continue;
                    }
                    let Some((cnt, arr_base, el)) = read_array(p, dsd, m_slots, co) else {
                        continue;
                    };
                    let esz = pso_elem_size(p, el);
                    if esz == 0 {
                        continue;
                    }
                    let mut title_hash: Option<u32> = None;
                    for i in 0..cnt {
                        let so = arr_base + i * esz;
                        let stype = read_u32_member(d, so, m_stype);
                        if stype != hashes::DISPLAY_SLOT_TITLE {
                            continue;
                        }
                        if let Some((hcnt, hbase, hel)) = read_array(p, ssd, m_hashes, so) {
                            if pso_elem_size(p, hel) == 4 {
                                for j in 0..hcnt {
                                    let lh = le32(d, hbase + j * 4);
                                    if lh != 0 {
                                        title_hash = Some(lh);
                                        break;
                                    }
                                }
                            }
                        }
                        if title_hash.is_some() {
                            break;
                        }
                    }
                    if let Some(lh) = title_hash {
                        display_entries.entry(id).or_insert(lh);
                        labels.insert(id, lh);
                        found_any = true;
                    }
                }
            }
        }
    }

    // 2. Secondary: `78a842ad` (`CATALOG_ITEM`) `6c42f444` (resolve through `display_entries` first)
    if let Some(csd) = p.structs.get(&hashes::CATALOG_ITEM) {
        if let (Some(m_id), Some(m_lbl)) = (
            find_member(csd, hashes::COMMON_ID_FIELD, None),
            find_member(csd, hashes::CATALOG_LABEL_FIELD, None),
        ) {
            let mut holders: Vec<(u32, usize)> = Vec::new();
            for (&sh, sd) in &p.structs {
                if sh == hashes::CATALOG_ITEM {
                    holders.push((sh, 0));
                } else {
                    for m in &sd.members {
                        if m.ty == 0x05 && m.extra == hashes::CATALOG_ITEM {
                            holders.push((sh, m.off as usize));
                        }
                    }
                }
            }
            for (sh, rel_off) in holders {
                for obj_off in p.meta().objects(sh) {
                    let co = obj_off + rel_off;
                    let id = read_u32_member(d, co, m_id);
                    let lbl = read_u32_member(d, co, m_lbl);
                    if id != 0 && lbl != 0 {
                        let resolved = display_entries.get(&lbl).copied().unwrap_or(lbl);
                        labels.entry(id).or_insert(resolved);
                        found_any = true;
                    }
                }
            }
        }
    }

    found_any
}

/// Walk `pack/story000/story000.rpf` and its nested archives through the RPF9
/// table of contents to read Tier B shop inventories, prices, and catalog labels.
fn read_tier_b(game_root: &Path, ws: &Workspace) -> Result<RawTierB, String> {
    use crate::rpf9toc;
    let a = ws
        .resolve(crate::cutscene::STORY_ARCHIVE)
        .map_err(|_| "story archive not found in game folder; showing universal catalogs only".to_string())?;
    let mut cipher = crate::gamecipher::open(game_root)
        .map_err(|e| format!("store inventories require table-of-contents access ({e:#}); showing universal catalogs only"))?;
    let mut f = std::fs::File::open(&a.path).map_err(|e| format!("open {}: {e}", a.path.display()))?;

    let mut raw = RawTierB::default();
    let (mut got_inv, mut got_cost, mut got_cat) = (false, false, false);
    let mut todo = vec![0u64];
    while let Some(base) = todo.pop() {
        let Ok(toc) = rpf9toc::open_toc(cipher.as_mut(), &mut f, base) else {
            continue;
        };
        if !toc.has_entries() {
            continue;
        }
        let Ok(files) = toc.files() else {
            continue;
        };
        for e in &files {
            if e.resource.is_some() || e.unpacked < 1024 || e.unpacked > MAX_SHOP_PSO {
                continue;
            }
            let Ok((d, _)) = rpf9toc::read_file(cipher.as_mut(), &mut f, base, e) else {
                continue;
            };
            if !pso::is_pso(&d) {
                continue;
            }
            let Some(p) = pso::parse(&d) else {
                continue;
            };
            if !got_inv && p.structs.contains_key(&hashes::SHOP_INV_ROOT) {
                got_inv = parse_shop_inventory_pso(&p, &mut raw);
            }
            if !got_cost && p.structs.contains_key(&hashes::COST_VALUE) {
                got_cost = parse_cost_pso(&p, &mut raw.prices);
            }
            if !got_cat
                && (p.structs.contains_key(&hashes::CATALOG_ITEM)
                    || p.structs.contains_key(&hashes::CATALOG_DISPLAY_ENTRY))
            {
                got_cat = parse_catalog_labels_pso(&p, &mut raw.catalog_labels);
            }
            if got_inv && got_cost && got_cat {
                break;
            }
        }
        if got_inv && got_cost && got_cat {
            break;
        }
        todo.extend(rpf9toc::nested_archives(&mut f, base, &files).into_iter().map(|o| base + o));
    }
    if !got_inv {
        return Err("shop inventory PSO not found in story archive; showing universal catalogs only".into());
    }
    Ok(raw)
}

// ---------------------------------------------------------------------------
// Dynamic category, slot, fit, and English text-table resolution
// ---------------------------------------------------------------------------

/// Standard wardrobe category vocabulary (hashed dynamically via `joaat`).
const GENERIC_CATEGORIES: &[&str] = &[
    "hair", "beard", "beards", "brows", "eyebrows", "lashes", "eyelashes", "wigs", "bodyhair", "chesthair",
    "armpithair", "leghair", "genitalhair", "stubble", "makeup", "lipstick", "blush", "eyeshadow", "eyeliner",
    "shirts", "tshirts", "tanktops", "hoodies", "jackets", "coats", "vests", "sweaters", "tops", "blouses",
    "pants", "shorts", "skirts", "jeans", "leggings", "bottoms",
    "dresses", "jumpsuits", "swimwear", "bodysuits", "outfits", "suits", "lingerie",
    "shoes", "boots", "sandals", "heels", "sneakers", "slippers", "socks",
    "hats", "caps", "helmets", "beanies", "headwear",
    "glasses", "eyewear", "sunglasses", "masks", "bandanas", "scarves", "ties", "neckwear",
    "watches", "bracelets", "necklaces", "earrings", "rings", "piercings", "jewelry", "gloves", "belts",
    "bags", "backpacks", "nails", "underwear", "head", "eyes", "teeth", "tattoos", "tattoo",
];

fn category_name(cat_hash: u32, vocab: &HashMap<u32, &'static str>) -> Option<String> {
    if cat_hash == 0 {
        return None;
    }
    if let Some(&w) = vocab.get(&cat_hash) {
        return Some(w.to_string());
    }
    if let Some(n) = crate::names::lookup(cat_hash, crate::names::Ctx::Field).filter(|n| !n.is_empty()) {
        return Some(n);
    }
    Some(format!("{cat_hash:08x}"))
}

fn is_barbershop_category(cat: Option<&str>, drawable: Option<&str>) -> bool {
    if let Some(c) = cat {
        if matches!(
            c.to_ascii_lowercase().as_str(),
            "hair"
                | "beard"
                | "beards"
                | "brows"
                | "eyebrows"
                | "lashes"
                | "eyelashes"
                | "wigs"
                | "bodyhair"
                | "chesthair"
                | "armpithair"
                | "leghair"
                | "genitalhair"
                | "stubble"
                | "makeup"
                | "lipstick"
                | "blush"
                | "eyeshadow"
                | "eyeliner"
        ) {
            return true;
        }
    }
    if let Some(d) = drawable {
        let s = crate::pedlook::slot_of(d);
        if matches!(s.as_str(), "hair" | "beard" | "brows" | "lashes" | "body hair") {
            return true;
        }
    }
    false
}

fn is_excluded_body_part(cat: Option<&str>, drawable: Option<&str>) -> bool {
    if let Some(c) = cat {
        if matches!(c.to_ascii_lowercase().as_str(), "head" | "eyes" | "teeth") {
            return true;
        }
    }
    if let Some(d) = drawable {
        let low = d.to_ascii_lowercase();
        if low.ends_with("_fp") || low.contains("_fp_") {
            return true;
        }
        let s = crate::pedlook::slot_of(&low);
        if matches!(s.as_str(), "head" | "eyes" | "eyecaps" | "teeth" | "body upper" | "body lower" | "nipples" | "genitals") {
            return true;
        }
    }
    false
}

/// Map a clothing/barbershop category & drawable to a compact UI filter slot.
fn ui_slot(kind: CatalogKind, cat: Option<&str>, drawable: Option<&str>) -> String {
    if kind == CatalogKind::Barbershop {
        let c = cat.unwrap_or("").to_ascii_lowercase();
        let ds = drawable.map(crate::pedlook::slot_of).unwrap_or_default();
        return if c.contains("beard") || c == "stubble" || ds == "beard" {
            "Beards".into()
        } else if c.contains("brow") || ds == "brows" {
            "Brows".into()
        } else if c.contains("lash") || ds == "lashes" {
            "Lashes".into()
        } else if matches!(c.as_str(), "makeup" | "lipstick" | "blush" | "eyeshadow" | "eyeliner") {
            "Makeup".into()
        } else if c.contains("bodyhair") || c.contains("chesthair") || c.contains("armpithair") || c.contains("leghair") || ds == "body hair" {
            "Body Hair".into()
        } else {
            "Hair".into()
        };
    }
    if let Some(c) = cat {
        match c.to_ascii_lowercase().as_str() {
            "shirts" | "tshirts" | "tanktops" | "hoodies" | "jackets" | "coats" | "vests" | "sweaters" | "tops" | "blouses" => {
                return "Tops".into();
            }
            "pants" | "shorts" | "skirts" | "jeans" | "leggings" | "bottoms" => return "Bottoms".into(),
            "dresses" | "jumpsuits" | "swimwear" | "bodysuits" | "outfits" | "suits" | "lingerie" => return "Full".into(),
            "shoes" | "boots" | "sandals" | "heels" | "sneakers" | "slippers" | "socks" => return "Shoes".into(),
            "hats" | "caps" | "helmets" | "beanies" | "headwear" => return "Hats".into(),
            "glasses" | "eyewear" | "sunglasses" | "masks" | "bandanas" | "scarves" | "ties" | "neckwear"
            | "watches" | "bracelets" | "necklaces" | "earrings" | "rings" | "piercings" | "jewelry" | "gloves"
            | "belts" | "bags" | "backpacks" | "nails" | "underwear" => return "Accessories".into(),
            _ => {}
        }
    }
    if let Some(d) = drawable {
        return match crate::pedlook::slot_of(d).as_str() {
            "top" | "outer" => "Tops".into(),
            "bottom" => "Bottoms".into(),
            "full" => "Full".into(),
            "shoes" | "socks" => "Shoes".into(),
            "hat" => "Hats".into(),
            _ => "Accessories".into(),
        };
    }
    "Accessories".into()
}

/// True when `s` is a 3-character body-fit code (`mr1`, `fr1`, `mb1`, `fb1`, etc.).
fn is_body_fit_code(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 3
        && matches!(b[0], b'f' | b'm')
        && matches!(b[1], b'r' | b'b' | b'o' | b'c' | b'k' | b'i' | b'0')
        && b[2].is_ascii_digit()
}

/// Extract the 3-character body-fit token (`mr1`, `fr1`, etc.) from a drawable name.
pub(crate) fn drawable_fit_token(drawable: &str) -> Option<String> {
    drawable
        .split('_')
        .map(str::to_ascii_lowercase)
        .find(|t| is_body_fit_code(t))
}

/// Infer `"female"`, `"male"`, or `"unisex"` from drawable fit tokens (`fr1`/`mr1`/etc.).
pub(crate) fn fit_bucket(drawable: Option<&str>) -> String {
    let Some(tok) = drawable.and_then(drawable_fit_token) else {
        return "unisex".into();
    };
    if tok.starts_with('f') {
        "female".into()
    } else {
        "male".into()
    }
}

/// Pretty fallback label from a drawable name when no game text-table string exists.
///
/// Anchors structurally on the body-fit token (`mr1`/`fr1`/etc.) so character- or
/// story-prefixed garments keep their garment word instead of truncating to the
/// leading prefix tokens.
fn clean_drawable_label(drawable: &str) -> String {
    let stem = drawable_stem_key(drawable);
    let toks: Vec<&str> = stem.split('_').filter(|t| !t.is_empty()).collect();
    let keep_tok = |t: &&str| {
        !is_body_fit_code(t)
            && *t != "full"
            && *t != "regular"
            && *t != "slim"
            && *t != "loose"
            && *t != "non"
    };
    let parts: Vec<&str> = if let Some(fi) = toks.iter().position(|t| is_body_fit_code(t)) {
        let mut out: Vec<&str> = Vec::new();
        if fi > 0 {
            let before = toks[fi - 1];
            if !before.bytes().all(|b| b.is_ascii_digit())
                && before != "player"
                && before != "cs"
                && before != "ig"
                && !before.starts_with("story")
            {
                out.push(before);
            }
        }
        for t in toks[fi + 1..].iter().copied().filter(keep_tok) {
            if out.len() >= 3 {
                break;
            }
            out.push(t);
        }
        out
    } else {
        toks.iter().copied().filter(keep_tok).take(3).collect()
    };
    if parts.is_empty() {
        stem
    } else {
        parts.join(" ")
    }
}

/// Intersect one parsed text table with `want`, iterating whichever side is
/// smaller (`O(min(|table|, |want|))`) instead of scanning all 45k+ `want`
/// hashes per 50-entry table.
fn match_text_table_entries(table: &BTreeMap<u32, String>, want: &HashSet<u32>) -> Vec<(u32, String)> {
    if table.len() <= want.len() {
        table
            .iter()
            .filter_map(|(h, s)| want.contains(h).then(|| (*h, crate::text::plain(s))))
            .collect()
    } else {
        want.iter()
            .filter_map(|h| table.get(h).map(|s| (*h, crate::text::plain(s))))
            .collect()
    }
}

/// Read English strings from `data.rpf` text tables for the requested `u32` label hashes.
fn lookup_english_text(game_root: &Path, work: &Path, want: &HashSet<u32>) -> HashMap<u32, String> {
    if want.is_empty() {
        return HashMap::new();
    }
    let Ok(ix) = crate::scan::load_index(&crate::scan::index_path(&work.join("index"), "data.rpf")) else {
        return HashMap::new();
    };
    let path = game_root.join("data.rpf");
    let mut tables: Vec<(u64, Vec<(u32, String)>)> = ix
        .entries
        .par_iter()
        .filter(|e| e.sub == "7a" && e.usize <= 64 << 20)
        .filter_map(|e| {
            let b = crate::scan::read_entry(&path, e).ok()?;
            if !crate::text::is_text_table(&b) {
                return None;
            }
            let t = crate::text::parse(&b).ok()?;
            let hits = match_text_table_entries(&t, want);
            (!hits.is_empty()).then_some((e.off, hits))
        })
        .collect();
    tables.sort_by_key(|t| t.0);
    let mut out = HashMap::new();
    for (_, hits) in tables {
        for (h, s) in hits {
            let tr = s.trim();
            if !tr.is_empty() {
                out.entry(h).or_insert_with(|| tr.to_string());
            }
        }
    }
    out
}

/// Locate and parse the master wardrobe catalog PSO (`f795e8ba`) in `packs.rpf`.
fn load_master_wardrobe_pso(game_root: &Path, work: &Path) -> Result<Vec<RawWardrobeItem>> {
    let ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
    let ix = crate::scan::load_index(&ixp)
        .with_context(|| format!("packs.rpf index ({}); index packs.rpf first", ixp.display()))?;
    let packs_path = game_root.join("packs.rpf");
    let mut psos: Vec<&crate::scan::Entry> = ix
        .entries
        .iter()
        .filter(|e| e.kind == Kind::Pso && e.usize >= 64 * 1024)
        .collect();
    // Largest PSOs first so the master catalog is hit on the first couple checks.
    psos.sort_by(|a, b| b.usize.cmp(&a.usize));
    for e in psos {
        let Ok(b) = crate::scan::read_entry(&packs_path, e) else {
            continue;
        };
        if !b.windows(4).any(|w| w == hashes::WARDROBE_ITEM.to_le_bytes() || w == hashes::WARDROBE_ITEM.to_be_bytes()) {
            continue;
        }
        let Some(p) = pso::parse(&b) else {
            continue;
        };
        if p.structs.contains_key(&hashes::WARDROBE_ITEM) {
            let items = parse_wardrobe_catalog_pso(&p);
            if items.len() >= 1000 {
                return Ok(items);
            }
        }
    }
    Ok(Vec::new())
}

// ---------------------------------------------------------------------------
// Catalog assembly (Tier A + optional Tier B)
// ---------------------------------------------------------------------------

fn build_catalog(game_root: &Path, work: &Path) -> Result<ShopCatalog> {
    let ws = Workspace::new(game_root, work);
    let vocab: HashMap<u32, &'static str> = GENERIC_CATEGORIES.iter().map(|&w| (joaat(w), w)).collect();

    // 1. Build 64-bit asset_id -> drawable name map from `packs.rpf` + `asset_drawables_v2.json` + `hair_links.json`.
    let mut guid_to_drawable: HashMap<u64, String> = HashMap::new();
    let mut prefix_map: HashMap<u32, (String, String)> = HashMap::new();
    let packs_ixp = crate::scan::index_path(&work.join("index"), "packs.rpf");
    if let Ok(pix) = crate::scan::load_index(&packs_ixp) {
        let mut dr_names: Vec<String> = Vec::new();
        for e in &pix.entries {
            if e.rtype.as_deref() != Some("dr") {
                continue;
            }
            let Some(n) = e.name.as_deref() else { continue };
            let low = n.to_ascii_lowercase();
            guid_to_drawable.entry(meta7a::asset_id(&low)).or_insert_with(|| low.clone());
            dr_names.push(low);
        }
        prefix_map = crate::wardrobe::prefixes(dr_names.iter().map(String::as_str));
    }
    if let Ok(b) = std::fs::read(work.join("index").join("asset_drawables_v2.json")) {
        if let Ok(ad) = serde_json::from_slice::<crate::pedlook::AssetDrawables>(&b) {
            for (ghex, list) in ad.by_guid {
                if list.len() != 1 {
                    continue;
                }
                if let Ok(g) = u64::from_str_radix(&ghex, 16) {
                    guid_to_drawable.entry(g).or_insert_with(|| list[0].0.to_ascii_lowercase());
                }
            }
        }
    }
    let mut hair_grooms: HashMap<u64, Vec<u64>> = HashMap::new();
    if let Ok(b) = std::fs::read(work.join("index").join("hair_links.json")) {
        if let Ok(hl) = serde_json::from_slice::<crate::hairlink::HairLinks>(&b) {
            for (ghex, links) in hl.links {
                let Ok(g) = u64::from_str_radix(&ghex, 16) else { continue };
                if let Some(first) = links.first() {
                    if !first.placeholder.is_empty() {
                        guid_to_drawable.entry(g).or_insert_with(|| first.placeholder.to_ascii_lowercase());
                    }
                    let mut gs: Vec<u64> = first.grooms.clone();
                    gs.sort_unstable();
                    gs.dedup();
                    if !gs.is_empty() {
                        hair_grooms.insert(g, gs);
                    }
                }
            }
        }
    }

    // Material presets (non-fatal if `data.rpf` is not indexed)
    let mat_presets = crate::matlib::Index::load_or_build(&ws).ok();
    // Ped decorations (tattoos & body marks)
    let ped_deco = crate::peddeco::Catalogue::load_or_build(&ws).ok();

    // 2. Parse Tier A master wardrobe catalog (`packs.rpf`).
    let raw_items = load_master_wardrobe_pso(game_root, work)?;
    let by_id: HashMap<u32, usize> = raw_items.iter().enumerate().map(|(i, r)| (r.id, i)).collect();

    // 3. Parse optional Tier B (`story000.rpf` TOC).
    let (tier_b, has_stores, stores_note) = match read_tier_b(game_root, &ws) {
        Ok(tb) => (Some(tb), true, None),
        Err(msg) => (None, false, Some(msg)),
    };

    // 4. Collect all text-table hashes we want to resolve dynamically from `data.rpf`.
    let mut want_text: HashSet<u32> = HashSet::new();
    for r in &raw_items {
        want_text.insert(r.id);
    }
    if let Some(ref deco) = ped_deco {
        for d in &deco.decorations {
            want_text.insert(d.name);
        }
    }
    if let Some(ref tb) = tier_b {
        want_text.extend(tb.shop_type_items.keys().copied());
        for &(sid, stype, _) in &tb.stores {
            want_text.insert(sid);
            want_text.insert(stype);
        }
        want_text.extend(tb.catalog_labels.values().copied());
        want_text.extend(tb.menu_item_labels.values().copied());
        for cats in tb.item_menu_cats.values() {
            want_text.extend(cats.iter().copied());
        }
    }
    let text_map = lookup_english_text(game_root, work, &want_text);

    // Helper: walk `TemplateName` parent chain (item first, max depth 8, cycle-guarded)
    let chain_of = |start_idx: usize| -> Vec<&RawWardrobeItem> {
        let mut chain = vec![&raw_items[start_idx]];
        while chain.len() < 8 {
            let last = chain[chain.len() - 1];
            let next_id = [last.parent, last.preset]
                .into_iter()
                .find(|&x| x != 0 && by_id.contains_key(&x) && !chain.iter().any(|c| c.id == x));
            match next_id.and_then(|id| by_id.get(&id)) {
                Some(&ni) => chain.push(&raw_items[ni]),
                None => break,
            }
        }
        chain
    };

    // Helper: tag lookup along a chain
    let chain_tag_first = |chain: &[&RawWardrobeItem], key: u32| -> Option<u32> {
        chain.iter().find_map(|c| {
            c.tags.iter().find(|(k, _)| *k == key).and_then(|(_, v)| v.first().copied())
        })
    };
    let chain_tag_all = |chain: &[&RawWardrobeItem], key: u32| -> Vec<u32> {
        chain
            .iter()
            .find_map(|c| c.tags.iter().find(|(k, _)| *k == key && !c.tags.is_empty()).map(|(_, v)| v.clone()))
            .unwrap_or_default()
    };

    // 5. Build Tier A Clothing & Barbershop items, Barbershop hair dyes, and map tattoo-kit items -> `peddeco` ids.
    let mut items: Vec<CatalogItem> = Vec::new();
    let mut hair_dyes: Vec<HairDyeItem> = Vec::new();
    // peddeco decoration u32 name -> wardrobe KitName hashes that apply it (for Tier B tattoo store/price joining)
    let mut deco_to_kits: HashMap<u32, Vec<u32>> = HashMap::new();

    for idx in 0..raw_items.len() {
        let chain = chain_of(idx);
        let item = chain[0];
        let cat_hash = chain.iter().find_map(|c| (c.category != 0).then_some(c.category)).unwrap_or(0);
        let cat_str = category_name(cat_hash, &vocab);

        // Barbershop hair/beard/brow dye items carry `STRAND_COLOUR_TAG` (`b28c2b3f`: `[slot_cat, colour_set_hash]`)
        // without a mesh drawable. Capture them so `hairtone` & UI pickers get exact localized dye names.
        let strand_colour_pair = item
            .tags
            .iter()
            .find(|(k, v)| *k == hashes::TAG_STRAND_COLOUR && v.len() >= 2 && v[1] != 0)
            .map(|(_, v)| (v[0], v[1]));
        if let Some((slot_cat, cs_hash)) = strand_colour_pair {
            let (dye_label, dye_lhash) = resolve_item_label(&chain, None, tier_b.as_ref(), &text_map);
            if dye_lhash.is_some() || !dye_label.starts_with("Item 0x") {
                hair_dyes.push(HairDyeItem {
                    id: format!("{:08x}", item.id),
                    id_hash: item.id,
                    label: dye_label,
                    label_hash: dye_lhash,
                    category: format!("{slot_cat:08x}"),
                    colour_set: format!("{cs_hash:08x}"),
                    price: tier_b.as_ref().and_then(|tb| tb.prices.get(&item.id).copied()),
                });
            }
        }

        let asset_guid = chain.iter().find_map(|c| (c.asset_guid != 0).then_some(c.asset_guid));
        let mut drawable = asset_guid.and_then(|g| guid_to_drawable.get(&g).cloned());
        if drawable.is_none() {
            for &tk in &hashes::TAG_NAME_KEYS {
                if let Some(val) = chain_tag_first(&chain, tk) {
                    if let Some((_, full)) = prefix_map.get(&val) {
                        drawable = Some(full.clone());
                        break;
                    }
                }
            }
        }

        let decos_u32 = chain_tag_all(&chain, crate::peddeco::TAG);

        // If this wardrobe item carries skin decorations (tattoos) and no garment drawable,
        // record the kit -> peddeco link so tattoo parlor stores & prices attach to the tattoo!
        if drawable.is_none() && !decos_u32.is_empty() {
            if let Some(ref deco_cat) = ped_deco {
                let mut linked_skin_deco = false;
                for &dh in &decos_u32 {
                    for rec in deco_cat.records(dh) {
                        if crate::peddeco::skin_slot(rec.category).is_some() {
                            deco_to_kits.entry(rec.name).or_default().push(item.id);
                            linked_skin_deco = true;
                        }
                    }
                }
                if linked_skin_deco && !is_barbershop_category(cat_str.as_deref(), None) {
                    continue;
                }
            }
        }

        if is_excluded_body_part(cat_str.as_deref(), drawable.as_deref()) {
            continue;
        }

        let is_barber = is_barbershop_category(cat_str.as_deref(), drawable.as_deref());
        // Skip abstract template/system items that have neither a resolved drawable nor barbershop grooms.
        let grooms = asset_guid
            .and_then(|g| hair_grooms.get(&g).cloned())
            .unwrap_or_default();
        if drawable.is_none() && grooms.is_empty() {
            continue;
        }

        let kind = if is_barber { CatalogKind::Barbershop } else { CatalogKind::Clothing };
        let slot = ui_slot(kind, cat_str.as_deref(), drawable.as_deref());
        let fit = fit_bucket(drawable.as_deref());

        // Build ItemStyling along parent chain
        let preset_u32 = chain.iter().find_map(|c| (c.preset != 0).then_some(c.preset));
        let preset = preset_u32.map(|h| format!("{h:08x}"));
        let preset_colours = preset
            .as_deref()
            .and_then(|h| mat_presets.as_ref()?.colours(h))
            .map(|v| v.into_iter().map(|c| c.map(|c| [c[0], c[1], c[2]])).collect())
            .unwrap_or_default();

        let tint_chain: Vec<crate::pedtint::ChainItem> =
            chain.iter().map(|c| (c.id, c.palette, c.tints)).collect();
        let tint = crate::pedtint::resolve(&tint_chain);

        let colour = chain.iter().find_map(|c| c.colour);
        let colour_tag = chain
            .iter()
            .find_map(|c| {
                c.tags
                    .iter()
                    .find(|(k, _)| *k == hashes::TAG_COLOUR)
                    .and_then(|(_, vs)| vs.iter().find_map(|&v| crate::pedtint::colour_word(v)))
            })
            .map(|x| x.0.to_string());

        let skins: Vec<(String, String)> = chain
            .iter()
            .filter(|c| c.albedo != 0)
            .map(|c| {
                (
                    format!("{:016x}", c.albedo),
                    if c.normal != 0 { format!("{:016x}", c.normal) } else { "0".into() },
                )
            })
            .collect();

        let decorations: Vec<String> = decos_u32.iter().map(|&h| format!("{h:08x}")).collect();
        let hair_preset = chain_tag_first(&chain, crate::hairtone::TAG).map(|h| format!("{h:08x}"));
        let hair_colour_set = chain_tag_first(&chain, hashes::TAG_HAIR_COLOUR_SET).map(|h| format!("{h:08x}"));
        let material_map_preset = chain_tag_first(&chain, hashes::TAG_MAT_MAP_PRESET).map(|h| format!("{h:08x}"));

        let styling = ItemStyling {
            preset,
            preset_colours,
            tint_palette: tint.map(|t| format!("{:08x}", t.palette)),
            tint_rows: tint.map(|t| t.rows),
            tint_from_item: tint.map(|t| format!("{:08x}", t.item)),
            tint_default_palette: tint.is_some_and(|t| t.default_palette),
            colour,
            colour_tag,
            skins,
            decorations,
            hair_preset,
            hair_colour_set,
            material_map_preset,
        };
        let styling_opt = (styling.has_visual_override()
            || styling.colour_tag.is_some()
            || styling.hair_preset.is_some()
            || styling.hair_colour_set.is_some()
            || styling.material_map_preset.is_some())
        .then_some(styling);

        // Resolve base-state layer, hide masks, and accessory rig metadata along
        // the inheritance chain (matching `wardrobe.rs` precedence).
        let layer = chain.iter().find_map(|c| (c.layer != 0).then(|| format!("{:08x}", c.layer)));
        let masked = chain.iter().find(|c| !c.hides.is_empty() || !c.hides_sub.is_empty());
        let hides: Vec<(String, String)> = masked
            .map(|c| c.hides.iter().map(|(k, m)| (format!("{k:08x}"), m.clone())).collect())
            .unwrap_or_default();
        let hides_sub: Vec<(String, u32, String)> = masked
            .map(|c| c.hides_sub.iter().map(|(k, lod, m)| (format!("{k:08x}"), *lod, m.clone())).collect())
            .unwrap_or_default();
        let mut rig_presets: Vec<String> = Vec::new();
        let mut rig_asset_guids: Vec<String> = Vec::new();
        for c in &chain {
            for &h in &c.rig_presets {
                let hex = format!("{h:08x}");
                if !rig_presets.contains(&hex) {
                    rig_presets.push(hex);
                }
            }
            for &g in &c.rig_asset_guids {
                let hex = format!("{g:016x}");
                if !rig_asset_guids.contains(&hex) {
                    rig_asset_guids.push(hex);
                }
            }
        }

        // Resolve alternate wearable states across the `TemplateName` chain for
        // clothing items (tucked/untucked, open/half/closed, rolled sleeves,
        // hood up/down, cap forwards/backwards, etc.).
        let states = if kind == CatalogKind::Clothing {
            resolve_chain_states(
                &chain,
                &guid_to_drawable,
                drawable.as_deref(),
                &layer,
                &hides,
                &hides_sub,
                &rig_presets,
                &rig_asset_guids,
            )
        } else {
            Vec::new()
        };

        // Dynamic label: catalog text label -> menu text label -> item id text -> cleaned drawable
        let (label, label_hash) = resolve_item_label(&chain, drawable.as_deref(), tier_b.as_ref(), &text_map);

        items.push(CatalogItem {
            id: format!("{:08x}", item.id),
            id_hash: item.id,
            kind,
            label,
            label_hash,
            slot,
            category: cat_str,
            fit,
            drawable,
            asset_guid: asset_guid.map(|g| format!("{g:016x}")),
            styling: styling_opt,
            grooms,
            texture: None,
            textures: Vec::new(),
            price: tier_b.as_ref().and_then(|tb| tb.prices.get(&item.id).copied()),
            stores: Vec::new(),
            shop_types: Vec::new(),
            menu_categories: Vec::new(),
            layer,
            hides,
            hides_sub,
            rig_presets,
            rig_asset_guids,
            states,
        });
    }

    // 6. Build Tier A Tattoo items from `peddeco::Catalogue`.
    if let Some(ref deco_cat) = ped_deco {
        for rec in &deco_cat.decorations {
            let Some(skin_slot) = crate::peddeco::skin_slot(rec.category) else {
                continue;
            };
            let mut texs: Vec<String> = Vec::new();
            for l in &rec.layers {
                for &th in &l.textures {
                    if th != 0 {
                        let s = format!("{th:016x}");
                        if !texs.contains(&s) {
                            texs.push(s);
                        }
                    }
                }
            }
            if texs.is_empty() {
                continue;
            }
            let slot = match skin_slot {
                "body upper" => "Upper",
                "body lower" => "Lower",
                _ => "Head",
            }
            .to_string();

            // Pick best label/price from linked tattoo wardrobe kits (if any) or direct text table.
            let kits = deco_to_kits.get(&rec.name);
            let price = tier_b.as_ref().and_then(|tb| {
                tb.prices.get(&rec.name).copied().or_else(|| {
                    kits.and_then(|ks| ks.iter().find_map(|k| tb.prices.get(k).copied()))
                })
            });
            let (label, label_hash) = resolve_tattoo_label(rec.name, &slot, kits, tier_b.as_ref(), &text_map);

            items.push(CatalogItem {
                id: format!("{:08x}", rec.name),
                id_hash: rec.name,
                kind: CatalogKind::Tattoo,
                label,
                label_hash,
                slot,
                category: Some(skin_slot.to_string()),
                fit: "unisex".into(),
                drawable: None,
                asset_guid: None,
                styling: None,
                grooms: Vec::new(),
                texture: texs.first().cloned(),
                textures: texs,
                price,
                stores: Vec::new(),
                shop_types: Vec::new(),
                menu_categories: Vec::new(),
                layer: None,
                hides: Vec::new(),
                hides_sub: Vec::new(),
                rig_presets: Vec::new(),
                rig_asset_guids: Vec::new(),
                states: Vec::new(),
            });
        }
    }

    // 7. Attach Tier B shop types, individual stores, and menu categories to items.
    let mut shop_types: Vec<ShopType> = Vec::new();
    let mut stores: Vec<ShopStore> = Vec::new();
    if let Some(ref tb) = tier_b {
        attach_tier_b(&mut items, &deco_to_kits, tb, &text_map, &mut shop_types, &mut stores);
    }

    // Deterministic sort: Clothing -> Barbershop -> Tattoo, then slot, label, id
    items.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.slot.cmp(&b.slot))
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.id_hash.cmp(&b.id_hash))
    });

    hair_dyes.sort_by(|a, b| {
        a.label
            .cmp(&b.label)
            .then_with(|| a.colour_set.cmp(&b.colour_set))
            .then_with(|| a.id_hash.cmp(&b.id_hash))
    });

    Ok(ShopCatalog {
        version: VERSION,
        has_stores,
        stores_note,
        shop_types,
        stores,
        items,
        hair_dyes,
        by_drawable_stem: HashMap::new(),
        by_id: HashMap::new(),
    }
    .indexed())
}

/// Heuristic filter rejecting ambient pedestrian dialogue lines that collide
/// by 32-bit hash when falling back to raw `item.id` text lookups.
fn looks_like_dialogue(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.len() > 72 || t.contains('\n') {
        return true;
    }
    if t.contains(". ") || t.contains("? ") {
        return true;
    }
    if (t.ends_with('.') && !t.ends_with("...")) || t.ends_with('?') {
        return true;
    }
    false
}

/// Resolve all distinct wearable garment states along an item's `TemplateName`
/// inheritance chain, deduplicating by `(drawable_lower, self_hide_mask)` so
/// same-drawable states with distinct `0x2758_22c4` (`self`) hide masks are
/// preserved alongside sibling-drawable swaps. Returns a non-empty list when
/// `>= 2` distinct states exist or when a single state carries a non-zero
/// `0x2758_22c4` self-hide mask (base state at index 0).
#[allow(clippy::too_many_arguments)]
fn resolve_chain_states(
    chain: &[&RawWardrobeItem],
    guid_to_drawable: &HashMap<u64, String>,
    base_drawable: Option<&str>,
    base_layer: &Option<String>,
    base_hides: &[(String, String)],
    base_hides_sub: &[(String, u32, String)],
    base_rig_presets: &[String],
    base_rig_asset_guids: &[String],
) -> Vec<CatalogItemState> {
    // Collect distinct `StateName` keys in chain order (leaf -> parent).
    let mut state_keys: Vec<u32> = Vec::new();
    for c in chain {
        for s in &c.raw_states {
            if !state_keys.contains(&s.state_name) {
                state_keys.push(s.state_name);
            }
        }
    }
    let base_family = base_drawable.and_then(garment_base_key);
    let base_self_mask = extract_self_hide_mask(base_hides);
    let mut out: Vec<CatalogItemState> = Vec::new();
    let mut seen_keys: HashSet<(String, Option<String>)> = HashSet::new();
    for &sk in &state_keys {
        // Merge fields for `StateName == sk` along the chain (leaf wins).
        let matches: Vec<&RawWardrobeState> = chain
            .iter()
            .filter_map(|c| c.raw_states.iter().find(|s| s.state_name == sk))
            .collect();
        let Some(ag) = matches.iter().find_map(|s| (s.asset_guid != 0).then_some(s.asset_guid)) else {
            continue;
        };
        let Some(dr_raw) = guid_to_drawable.get(&ag) else {
            continue;
        };
        let dr = dr_raw.to_ascii_lowercase();
        if dr.contains("_fp") || dr.contains("_cull") || dr.ends_with("_undertshirt") {
            continue;
        }
        // Reject stray cross-character or cross-garment states inherited from a
        // shared parent `TemplateName` when both drawables have known base keys
        // belonging to different garment families.
        if let (Some(ref bf), Some(sf)) = (&base_family, garment_base_key(&dr)) {
            if sf != *bf {
                continue;
            }
        }
        let layer = matches
            .iter()
            .find_map(|s| (s.layer != 0).then(|| format!("{:08x}", s.layer)))
            .or_else(|| base_layer.clone());
        let masked = matches.iter().find(|s| !s.hides.is_empty() || !s.hides_sub.is_empty());
        let hides: Vec<(String, String)> = match masked {
            Some(s) => s.hides.iter().map(|(k, m)| (format!("{k:08x}"), m.clone())).collect(),
            None => base_hides.to_vec(),
        };
        let hides_sub: Vec<(String, u32, String)> = match masked {
            Some(s) => s
                .hides_sub
                .iter()
                .map(|(k, lod, m)| (format!("{k:08x}"), *lod, m.clone()))
                .collect(),
            None => base_hides_sub.to_vec(),
        };
        let self_hide_mask = extract_self_hide_mask(&hides);
        if !seen_keys.insert((dr.clone(), self_hide_mask.clone())) {
            continue;
        }
        let mut rig_presets: Vec<String> = Vec::new();
        let mut rig_asset_guids: Vec<String> = Vec::new();
        for s in &matches {
            for &h in &s.rig_presets {
                let hex = format!("{h:08x}");
                if !rig_presets.contains(&hex) {
                    rig_presets.push(hex);
                }
            }
            for &g in &s.rig_asset_guids {
                let hex = format!("{g:016x}");
                if !rig_asset_guids.contains(&hex) {
                    rig_asset_guids.push(hex);
                }
            }
        }
        if rig_presets.is_empty() && rig_asset_guids.is_empty() {
            rig_presets = base_rig_presets.to_vec();
            rig_asset_guids = base_rig_asset_guids.to_vec();
        }
        out.push(CatalogItemState {
            state_id: format!("{sk:08x}"),
            label: garment_state_label(&dr),
            drawable: dr,
            asset_guid: Some(format!("{ag:016x}")),
            layer,
            hides,
            hides_sub,
            self_hide_mask,
            rig_presets,
            rig_asset_guids,
        });
    }
    let keep = out.len() >= 2 || (out.len() == 1 && out[0].self_hide_mask.is_some());
    if !keep {
        return Vec::new();
    }
    // Keep the item's primary/base state at index 0 for predictable UI defaults.
    if let Some(bd) = base_drawable {
        let bd_low = bd.to_ascii_lowercase();
        let pos = out
            .iter()
            .position(|s| s.drawable == bd_low && s.self_hide_mask == base_self_mask)
            .or_else(|| out.iter().position(|s| s.drawable == bd_low));
        if let Some(pos) = pos {
            if pos > 0 {
                let first = out.remove(pos);
                out.insert(0, first);
            }
        }
    }
    simplify_state_labels(&mut out);
    out
}

fn resolve_item_label(
    chain: &[&RawWardrobeItem],
    drawable: Option<&str>,
    tier_b: Option<&RawTierB>,
    text_map: &HashMap<u32, String>,
) -> (String, Option<String>) {
    let id = chain[0].id;
    if let Some(tb) = tier_b {
        if let Some(&lh) = tb.catalog_labels.get(&id) {
            if let Some(s) = text_map.get(&lh) {
                return (s.clone(), Some(format!("{lh:08x}")));
            }
        }
        if let Some(&lh) = tb.menu_item_labels.get(&id) {
            if let Some(s) = text_map.get(&lh) {
                return (s.clone(), Some(format!("{lh:08x}")));
            }
        }
        // Walk TemplateName parents for shared catalog titles when the child variant has no own label
        for parent in &chain[1..] {
            if let Some(&lh) = tb.catalog_labels.get(&parent.id) {
                if let Some(s) = text_map.get(&lh) {
                    return (s.clone(), Some(format!("{lh:08x}")));
                }
            }
        }
    }
    if let Some(s) = text_map.get(&id).filter(|s| !looks_like_dialogue(s)) {
        return (s.clone(), Some(format!("{id:08x}")));
    }
    if let Some(n) = crate::names::lookup(id, crate::names::Ctx::Field).filter(|n| !n.is_empty()) {
        return (n, None);
    }
    if let Some(d) = drawable {
        return (clean_drawable_label(d), None);
    }
    (format!("Item 0x{id:08x}"), None)
}

fn resolve_tattoo_label(
    deco_hash: u32,
    slot: &str,
    kits: Option<&Vec<u32>>,
    tier_b: Option<&RawTierB>,
    text_map: &HashMap<u32, String>,
) -> (String, Option<String>) {
    if let Some(tb) = tier_b {
        if let Some(&lh) = tb.catalog_labels.get(&deco_hash) {
            if let Some(s) = text_map.get(&lh) {
                return (s.clone(), Some(format!("{lh:08x}")));
            }
        }
        if let Some(ks) = kits {
            for &k in ks {
                if let Some(&lh) = tb.catalog_labels.get(&k).or_else(|| tb.menu_item_labels.get(&k)) {
                    if let Some(s) = text_map.get(&lh) {
                        return (s.clone(), Some(format!("{lh:08x}")));
                    }
                }
            }
        }
    }
    if let Some(s) = text_map.get(&deco_hash).filter(|s| !looks_like_dialogue(s)) {
        return (s.clone(), Some(format!("{deco_hash:08x}")));
    }
    if let Some(n) = crate::names::lookup(deco_hash, crate::names::Ctx::Field).filter(|n| !n.is_empty()) {
        return (n, None);
    }
    (format!("{slot} Tattoo 0x{deco_hash:08x}"), None)
}

fn attach_tier_b(
    items: &mut [CatalogItem],
    deco_to_kits: &HashMap<u32, Vec<u32>>,
    tb: &RawTierB,
    text_map: &HashMap<u32, String>,
    shop_types_out: &mut Vec<ShopType>,
    stores_out: &mut Vec<ShopStore>,
) {
    // Map every shop item hash (wardrobe KitName or peddeco name) -> indices into `items`
    let mut hash_to_item_idxs: HashMap<u32, Vec<usize>> = HashMap::new();
    for (idx, it) in items.iter().enumerate() {
        hash_to_item_idxs.entry(it.id_hash).or_default().push(idx);
        if it.kind == CatalogKind::Tattoo {
            if let Some(kits) = deco_to_kits.get(&it.id_hash) {
                for &k in kits {
                    hash_to_item_idxs.entry(k).or_default().push(idx);
                }
            }
        }
    }

    // Collect every shop type that links to at least one catalog item (either directly or via a store)
    let mut type_item_idxs: BTreeMap<u32, BTreeSet<usize>> = BTreeMap::new();
    for (&stype, refs) in &tb.shop_type_items {
        let entry = type_item_idxs.entry(stype).or_default();
        for &r in refs {
            if let Some(idxs) = hash_to_item_idxs.get(&r) {
                entry.extend(idxs.iter().copied());
            }
        }
    }
    let mut store_rows: Vec<(u32, u32, BTreeSet<usize>)> = Vec::new();
    for (store_hash, stype, refs) in &tb.stores {
        let mut matched: BTreeSet<usize> = BTreeSet::new();
        for &r in refs {
            if let Some(idxs) = hash_to_item_idxs.get(&r) {
                matched.extend(idxs.iter().copied());
            }
        }
        if !matched.is_empty() {
            type_item_idxs.entry(*stype).or_default().extend(matched.iter().copied());
            store_rows.push((*store_hash, *stype, matched));
        }
    }

    // Keep only shop types with at least one linked catalog item, sorted by item count desc then hash
    let mut active_types: Vec<(u32, BTreeSet<usize>)> = type_item_idxs
        .into_iter()
        .filter(|(_, s)| !s.is_empty())
        .collect();
    active_types.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

    let mut type_hash_to_idx: HashMap<u32, u32> = HashMap::new();
    let mut kind_seq: BTreeMap<&'static str, usize> = BTreeMap::new();

    for (stype_hash, matched_idxs) in active_types {
        let mut counts = [0usize; 3];
        for &i in &matched_idxs {
            counts[items[i].kind as usize] += 1;
        }
        let dominant = if counts[CatalogKind::Barbershop as usize] >= counts[CatalogKind::Clothing as usize]
            && counts[CatalogKind::Barbershop as usize] >= counts[CatalogKind::Tattoo as usize]
        {
            "Barbershop"
        } else if counts[CatalogKind::Tattoo as usize] >= counts[CatalogKind::Clothing as usize] {
            "Tattoo Parlor"
        } else {
            "Clothing Shop"
        };

        let label = text_map
            .get(&stype_hash)
            .cloned()
            .or_else(|| crate::names::lookup(stype_hash, crate::names::Ctx::Field).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| {
                let n = kind_seq.entry(dominant).or_insert(0);
                *n += 1;
                if *n == 1 {
                    format!("{dominant} (0x{stype_hash:08x})")
                } else {
                    format!("{dominant} #{n} (0x{stype_hash:08x})")
                }
            });

        let tidx = shop_types_out.len() as u32;
        type_hash_to_idx.insert(stype_hash, tidx);
        shop_types_out.push(ShopType {
            hash: stype_hash,
            hash_hex: format!("{stype_hash:08x}"),
            label,
            item_count: matched_idxs.len(),
            store_count: 0,
        });
        for &i in &matched_idxs {
            items[i].shop_types.push(tidx);
        }
    }

    // Sort stores by shop_type_index, item count desc, hash
    store_rows.sort_by(|a, b| {
        let ta = type_hash_to_idx.get(&a.1).copied().unwrap_or(u32::MAX);
        let tb_i = type_hash_to_idx.get(&b.1).copied().unwrap_or(u32::MAX);
        ta.cmp(&tb_i).then_with(|| b.2.len().cmp(&a.2.len())).then_with(|| a.0.cmp(&b.0))
    });

    let mut per_type_seq: HashMap<u32, usize> = HashMap::new();
    for (store_hash, stype_hash, matched_idxs) in store_rows {
        let Some(&tidx) = type_hash_to_idx.get(&stype_hash) else {
            continue;
        };
        let n = per_type_seq.entry(tidx).or_insert(0);
        *n += 1;
        let base_type_name = shop_types_out[tidx as usize]
            .label
            .split(" (0x")
            .next()
            .unwrap_or("Store");
        let label = text_map
            .get(&store_hash)
            .cloned()
            .or_else(|| crate::names::lookup(store_hash, crate::names::Ctx::Field).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| format!("{base_type_name} #{n} ({} items)", matched_idxs.len()));

        let sidx = stores_out.len() as u32;
        shop_types_out[tidx as usize].store_count += 1;
        stores_out.push(ShopStore {
            hash: store_hash,
            hash_hex: format!("{store_hash:08x}"),
            shop_type_index: tidx,
            shop_type_hash: stype_hash,
            label,
            item_count: matched_idxs.len(),
        });
        for &i in &matched_idxs {
            items[i].stores.push(sidx);
        }
    }

    // Attach resolved menu category labels to items
    for it in items.iter_mut() {
        let mut keys = vec![it.id_hash];
        if it.kind == CatalogKind::Tattoo {
            if let Some(kits) = deco_to_kits.get(&it.id_hash) {
                keys.extend(kits.iter().copied());
            }
        }
        for k in keys {
            if let Some(cat_hashes) = tb.item_menu_cats.get(&k) {
                for &ch in cat_hashes {
                    let lbl = text_map
                        .get(&ch)
                        .cloned()
                        .or_else(|| crate::names::lookup(ch, crate::names::Ctx::Field).filter(|s| !s.is_empty()))
                        .unwrap_or_else(|| format!("0x{ch:08x}"));
                    if !it.menu_categories.contains(&lbl) {
                        it.menu_categories.push(lbl);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_catalog() -> ShopCatalog {
        let cat = ShopCatalog {
            version: VERSION,
            has_stores: true,
            stores_note: None,
            shop_types: vec![
                ShopType {
                    hash: 0x1111_0001,
                    hash_hex: "11110001".into(),
                    label: "Clothing Shop (0x11110001)".into(),
                    item_count: 2,
                    store_count: 1,
                },
                ShopType {
                    hash: 0x2222_0002,
                    hash_hex: "22220002".into(),
                    label: "Tattoo Parlor (0x22220002)".into(),
                    item_count: 1,
                    store_count: 1,
                },
            ],
            stores: vec![
                ShopStore {
                    hash: 0xaaaa_0001,
                    hash_hex: "aaaa0001".into(),
                    shop_type_index: 0,
                    shop_type_hash: 0x1111_0001,
                    label: "Clothing Shop #1 (2 items)".into(),
                    item_count: 2,
                },
                ShopStore {
                    hash: 0xbbbb_0002,
                    hash_hex: "bbbb0002".into(),
                    shop_type_index: 1,
                    shop_type_hash: 0x2222_0002,
                    label: "Tattoo Parlor #1 (1 items)".into(),
                    item_count: 1,
                },
            ],
            items: vec![
                CatalogItem {
                    id: "00001001".into(),
                    id_hash: 0x0000_1001,
                    kind: CatalogKind::Clothing,
                    label: "Racing Jacket Blue".into(),
                    label_hash: Some("cafe0001".into()),
                    slot: "Tops".into(),
                    category: Some("jackets".into()),
                    fit: "female".into(),
                    drawable: Some("jackettest_fr1_000_full".into()),
                    asset_guid: Some("1111222233334444".into()),
                    styling: Some(ItemStyling {
                        preset: Some("aabbccdd".into()),
                        decorations: vec!["deadbeef".into()],
                        colour_tag: Some("blue".into()),
                        ..Default::default()
                    }),
                    grooms: vec![],
                    texture: None,
                    textures: vec![],
                    price: Some(450),
                    stores: vec![0],
                    shop_types: vec![0],
                    menu_categories: vec!["Jackets".into()],
                    layer: Some("15793985".into()),
                    hides: vec![("189c9bf8".into(), "00060000".into())],
                    hides_sub: vec![("189c9bf8".into(), 1, "00060001".into())],
                    rig_presets: vec!["dead1234".into()],
                    rig_asset_guids: vec!["1111222233334444".into()],
                    states: vec![
                        CatalogItemState {
                            state_id: "0000aa01".into(),
                            label: "Closed · Tucked".into(),
                            drawable: "jackettest_fr1_000_regular_c_tu_long_full".into(),
                            asset_guid: Some("1111222233334444".into()),
                            layer: Some("15793985".into()),
                            hides: vec![("189c9bf8".into(), "00060000".into())],
                            hides_sub: vec![("189c9bf8".into(), 1, "00060001".into())],
                            self_hide_mask: None,
                            rig_presets: vec!["dead1234".into()],
                            rig_asset_guids: vec!["1111222233334444".into()],
                        },
                        CatalogItemState {
                            state_id: "0000aa02".into(),
                            label: "Open · Untucked".into(),
                            drawable: "jackettest_fr1_000_regular_o_un_long_full".into(),
                            asset_guid: Some("1111222233335555".into()),
                            layer: Some("752a6eba".into()),
                            hides: vec![("15793985".into(), "0000ffff".into())],
                            hides_sub: vec![],
                            self_hide_mask: None,
                            rig_presets: vec!["dead5678".into()],
                            rig_asset_guids: vec![],
                        },
                    ],
                },
                CatalogItem {
                    id: "00001002".into(),
                    id_hash: 0x0000_1002,
                    kind: CatalogKind::Barbershop,
                    label: "Short Wave".into(),
                    label_hash: Some("cafe0002".into()),
                    slot: "Hair".into(),
                    category: Some("hair".into()),
                    fit: "male".into(),
                    drawable: Some("hairtest_mr1_001_full".into()),
                    asset_guid: Some("5555666677778888".into()),
                    styling: None,
                    grooms: vec![0x123400, 0x123800],
                    texture: None,
                    textures: vec![],
                    price: Some(65),
                    stores: vec![0],
                    shop_types: vec![0],
                    menu_categories: vec!["Hairstyles".into()],
                    layer: None,
                    hides: vec![],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    states: vec![],
                },
                CatalogItem {
                    id: "00002001".into(),
                    id_hash: 0x0000_2001,
                    kind: CatalogKind::Tattoo,
                    label: "Anchor Sleeve".into(),
                    label_hash: Some("cafe0003".into()),
                    slot: "Upper".into(),
                    category: Some("body upper".into()),
                    fit: "unisex".into(),
                    drawable: None,
                    asset_guid: None,
                    styling: None,
                    grooms: vec![],
                    texture: Some("0123456789abcdef".into()),
                    textures: vec!["0123456789abcdef".into()],
                    price: Some(300),
                    stores: vec![1],
                    shop_types: vec![1],
                    menu_categories: vec!["Sleeves".into()],
                    layer: None,
                    hides: vec![],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    states: vec![],
                },
            ],
            hair_dyes: vec![HairDyeItem {
                id: "00003001".into(),
                id_hash: 0x0000_3001,
                label: "Jet Black".into(),
                label_hash: Some("cafe0004".into()),
                category: "864b03ae".into(),
                colour_set: "22334455".into(),
                price: Some(30),
            }],
            by_drawable_stem: HashMap::new(),
            by_id: HashMap::new(),
        };
        cat.indexed()
    }

    #[test]
    fn drawable_stem_and_fit_bucket_handle_cull_and_full_twins() {
        assert_eq!(drawable_stem_key("packs.rpf#JacketTest_FR1_000_Full.dr"), "jackettest_fr1_000");
        assert_eq!(drawable_stem_key("jackettest_fr1_000_cull_02"), "jackettest_fr1_000");
        assert_eq!(fit_bucket(Some("jackettest_fr1_000_full")), "female");
        assert_eq!(fit_bucket(Some("pants_mr1_005_full")), "male");
        assert_eq!(fit_bucket(Some("hat_000_full")), "unisex");
        assert_eq!(fit_bucket(None), "unisex");
    }

    #[test]
    fn catalog_filtering_and_sold_in_lookup_work_across_all_three_modes() {
        let cat = synthetic_catalog();

        // Stem lookup matches `_full` and `_cull_01` twins identically
        let matched = cat.items_for_drawable("jackettest_fr1_000_cull_01");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, "00001001");
        assert!(matched[0].styling.as_ref().unwrap().has_visual_override());

        let sold = cat.sold_in_drawable("jackettest_fr1_000_full");
        assert_eq!(sold.len(), 1);
        assert_eq!(sold[0].price, Some(450));
        assert_eq!(sold[0].store.as_deref(), Some("Clothing Shop #1 (2 items)"));
        assert_eq!(sold[0].menu_category.as_deref(), Some("Jackets"));

        // Mode, fit, store, and search filters
        let clothing = cat.filter(&ShopQuery { kind: Some(CatalogKind::Clothing), ..Default::default() });
        assert_eq!(clothing.len(), 1);
        assert_eq!(clothing[0].label, "Racing Jacket Blue");

        let hair = cat.filter(&ShopQuery { kind: Some(CatalogKind::Barbershop), fit: Some("m"), ..Default::default() });
        assert_eq!(hair.len(), 1);
        assert_eq!(hair[0].grooms, vec![0x123400, 0x123800]);

        let tat = cat.filter(&ShopQuery { kind: Some(CatalogKind::Tattoo), store: Some("bbbb0002"), ..Default::default() });
        assert_eq!(tat.len(), 1);
        assert_eq!(tat[0].texture.as_deref(), Some("0123456789abcdef"));

        let by_color = cat.filter(&ShopQuery { search: Some("blue"), ..Default::default() });
        assert_eq!(by_color.len(), 1);
        assert_eq!(by_color[0].id, "00001001");

        // JSON round-trip preserves version, stores, and re-indexes O(1) lookup tables
        let json = serde_json::to_vec(&cat).unwrap();
        let rt = serde_json::from_slice::<ShopCatalog>(&json).unwrap().indexed();
        assert_eq!(rt.items_for_drawable("jackettest_fr1_000_full").len(), 1);
        assert_eq!(rt.get(0x0000_2001).unwrap().kind, CatalogKind::Tattoo);
    }

    #[test]
    fn parse_synthetic_shop_inventory_and_cost_psos() {
        // Build minimal synthetic `LSCH`-like PSOs in memory (zero game data)
        use crate::meta7a::{Member, StructDef};
        use crate::resource::Resource;

        // 1. Synthetic cost PSO: 15ab6cf1 -> 1e28ed16 -> 005e3366
        let mut sys = vec![0u8; 256];
        // Block 1 (at 0x00): 005e3366 (8B) = { currency=0x7777_0001, amount=275 }
        sys[0x00..0x04].copy_from_slice(&0x7777_0001u32.to_le_bytes());
        sys[0x04..0x08].copy_from_slice(&275i32.to_le_bytes());
        // Block 2 (at 0x20): 1e28ed16 (32B) = { ctype=COST_TYPE_BUY, entries=(ptr=blk1, cnt=1) }
        sys[0x20..0x24].copy_from_slice(&hashes::COST_TYPE_BUY.to_le_bytes());
        sys[0x28..0x30].copy_from_slice(&1u64.to_le_bytes()); // blk 1, off 0
        sys[0x30..0x32].copy_from_slice(&1u16.to_le_bytes());
        // Block 3 (at 0x60): 15ab6cf1 (32B) = { id=0x0000_1001, records=(ptr=blk2, cnt=1) }
        sys[0x60..0x64].copy_from_slice(&0x0000_1001u32.to_le_bytes());
        sys[0x68..0x70].copy_from_slice(&2u64.to_le_bytes()); // blk 2, off 0
        sys[0x70..0x72].copy_from_slice(&1u16.to_le_bytes());

        let m = |hash: u32, off: u32, ty: u8, reference: u16, extra: u32| Member { hash, off, ty, sub: 0, reference, extra };
        let mut structs = HashMap::new();
        structs.insert(
            hashes::COST_ENTRY,
            StructDef {
                hash: hashes::COST_ENTRY,
                size: 8,
                members: vec![m(hashes::ITEM_REF_ID, 0, 0x4d, 0, 0), m(hashes::COST_AMOUNT_FIELD, 4, 0x15, 0, 0)],
            },
        );
        structs.insert(
            hashes::COST_RECORD,
            StructDef {
                hash: hashes::COST_RECORD,
                size: 32,
                members: vec![
                    m(hashes::COMMON_ID_FIELD, 0, 0x4d, 0, 0),
                    m(0x100, 0, 0x05, 0, hashes::COST_ENTRY),
                    m(hashes::COST_ENTRIES_FIELD, 8, 0x52, 1, 0),
                ],
            },
        );
        structs.insert(
            hashes::COST_VALUE,
            StructDef {
                hash: hashes::COST_VALUE,
                size: 32,
                members: vec![
                    m(hashes::COMMON_ID_FIELD, 0, 0x4d, 0, 0),
                    m(0x100, 0, 0x05, 0, hashes::COST_RECORD),
                    m(hashes::COST_RECORDS_FIELD, 8, 0x52, 1, 0),
                ],
            },
        );
        let p = Pso {
            res: Resource { sys, gfx: vec![], gfx_base: 0 },
            structs,
            struct64: HashMap::new(),
            enums: HashMap::new(),
            blocks: vec![(hashes::COST_ENTRY, 8, 0x00), (hashes::COST_RECORD, 32, 0x20), (hashes::COST_VALUE, 32, 0x60)],
            root: Some(3),
        };
        let mut prices = HashMap::new();
        assert!(parse_cost_pso(&p, &mut prices));
        assert_eq!(prices.get(&0x0000_1001), Some(&275));

        // 2. Synthetic wardrobe PSO with `0x71` PropertyTags map carrying a `0x4a` decoration print hash
        let mut wsys = vec![0u8; 256];
        // Block 1 (at 0x00): array of 1 u32 (`0xdead_beef` decoration hash)
        wsys[0x00..0x04].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        // Block 2 (at 0x20): struct 0x100 (24B): { Key=peddeco::TAG at +0, Item=(ptr=blk1, cnt=1) at +8 }
        wsys[0x20..0x24].copy_from_slice(&crate::peddeco::TAG.to_le_bytes());
        wsys[0x28..0x30].copy_from_slice(&1u64.to_le_bytes());
        wsys[0x30..0x32].copy_from_slice(&1u16.to_le_bytes());
        // Block 3 (at 0x60): WARDROBE_ITEM (40B): { KitName=0x1234 at +0, PropertyTags=0x71 map(ptr=blk2 @ +16, cnt=1 @ +24) at +8 }
        wsys[0x60..0x64].copy_from_slice(&0x0000_1234u32.to_le_bytes());
        wsys[0x68..0x70].copy_from_slice(&1u64.to_le_bytes());
        wsys[0x70..0x78].copy_from_slice(&2u64.to_le_bytes()); // blk 2, off 0
        wsys[0x78..0x7a].copy_from_slice(&1u16.to_le_bytes());

        let mut wstructs = HashMap::new();
        wstructs.insert(
            0x100,
            StructDef {
                hash: 0x100,
                size: 24,
                members: vec![
                    m(hashes::MAP_KEY_FIELD, 0, 0x4a, 0, 0),
                    m(0x100, 0, 0x4a, 0, 0),
                    m(hashes::MAP_ITEM_FIELD, 8, 0x52, 1, 0),
                ],
            },
        );
        wstructs.insert(
            hashes::WARDROBE_ITEM,
            StructDef {
                hash: hashes::WARDROBE_ITEM,
                size: 40,
                members: vec![
                    m(hashes::ITEM_ID, 0, 0x4a, 0, 0),
                    m(hashes::ITEM_TAGS, 8, 0x71, 0, 0),
                ],
            },
        );
        let wp = Pso {
            res: Resource { sys: wsys, gfx: vec![], gfx_base: 0 },
            structs: wstructs,
            struct64: HashMap::new(),
            enums: HashMap::new(),
            blocks: vec![(0x4a, 4, 0x00), (0x100, 24, 0x20), (hashes::WARDROBE_ITEM, 40, 0x60)],
            root: Some(3),
        };
        let parsed = parse_wardrobe_catalog_pso(&wp);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].tags, vec![(crate::peddeco::TAG, vec![0xdead_beef])]);
    }

    static TEST_CACHE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn get_if_loaded_never_builds_and_loads_existing_cache() {
        let _guard = TEST_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("sixng_shops_nonblock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Missing shops_v1.json -> returns None immediately without building or creating files
        assert!(ShopCatalog::get_if_loaded(&dir).is_none());
        assert!(!ShopCatalog::path(&dir).exists());

        // Write a valid shops_v1.json cache -> get_if_loaded reads and caches it cleanly
        let cat = synthetic_catalog();
        let p = ShopCatalog::path(&dir);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, serde_json::to_vec(&cat).unwrap()).unwrap();

        let loaded = ShopCatalog::get_if_loaded(&dir).expect("loads existing shops_v1.json");
        assert_eq!(loaded.items.len(), cat.items.len());
        assert_eq!(loaded.sold_in_drawable("jackettest_fr1_000_full").len(), 1);

        // Second call hits in-memory cache even if disk file is removed
        let _ = std::fs::remove_file(&p);
        let hit = ShopCatalog::get_if_loaded(&dir).expect("in-memory cache hit");
        assert_eq!(hit.items.len(), cat.items.len());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_if_loaded_short_circuits_stale_v1_cache_until_updated() {
        let _guard = TEST_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("sixng_shops_stale_v1_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = ShopCatalog::path(&dir);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();

        // Write a stale v1 cache (older schema than VERSION = 2)
        let mut stale = synthetic_catalog();
        stale.version = VERSION - 1;
        std::fs::write(&p, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(!cache_header_version_matches(&p));

        let before = GET_IF_LOADED_DISK_PROBES.load(std::sync::atomic::Ordering::Relaxed);
        // First call probes disk once and caches the negative/stale sentinel;
        // subsequent UI-frame calls must short-circuit in O(1) without touching `load()`.
        for _ in 0..10 {
            assert!(ShopCatalog::get_if_loaded(&dir).is_none());
        }
        let after_stale = GET_IF_LOADED_DISK_PROBES.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(after_stale - before, 1, "stale v1 cache must only be probed once per file signature");

        // Replacing the file with a valid VERSION cache (different byte length / mtime)
        // invalidates the negative sentinel and loads cleanly.
        let mut fresh = synthetic_catalog();
        fresh.stores_note = Some("rebuilt".into());
        std::fs::write(&p, serde_json::to_vec(&fresh).unwrap()).unwrap();
        assert!(cache_header_version_matches(&p));
        let loaded = ShopCatalog::get_if_loaded(&dir).expect("rebuilt v2 cache loads immediately");
        assert_eq!(loaded.items.len(), fresh.items.len());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn match_text_table_entries_agrees_across_both_cardinality_branches() {
        let mut small_table = BTreeMap::new();
        small_table.insert(0x1111_0001, "~y~Golden Jacket~s~".to_string());
        small_table.insert(0x2222_0002, "Short Wave".to_string());

        // Branch 1: table.len() <= want.len() (iterates table)
        let mut big_want: HashSet<u32> = (0x3000_0000..0x3000_0040).collect();
        big_want.insert(0x1111_0001);
        let mut hits_inv = match_text_table_entries(&small_table, &big_want);
        hits_inv.sort_by_key(|(h, _)| *h);
        assert_eq!(hits_inv, vec![(0x1111_0001, "Golden Jacket".to_string())]);

        // Branch 2: table.len() > want.len() (iterates want)
        let mut small_want = HashSet::new();
        small_want.insert(0x2222_0002);
        let mut hits_dir = match_text_table_entries(&small_table, &small_want);
        hits_dir.sort_by_key(|(h, _)| *h);
        assert_eq!(hits_dir, vec![(0x2222_0002, "Short Wave".to_string())]);
    }

    #[test]
    fn resolve_tex_remap_matches_wardrobe_single_slot_rules() {
        let skins = vec![
            ("1111222233334444".to_string(), "0".to_string()),
            ("9999888877776666".to_string(), "aaaabbbbccccdddd".to_string()),
        ];
        // Remaps single bound diffusetex; ignores parent normal when leaf normal is 0 (wardrobe::set_textures parity)
        assert_eq!(
            resolve_tex_remap_from_slots(&skins, Some(0x5555_6666_7777_8888), Some(0x1234_5678_9abc_def0)),
            vec![(0x5555_6666_7777_8888, 0x1111_2222_3333_4444)]
        );
        // Same hash as bound -> no remap
        assert!(resolve_tex_remap_from_slots(&skins, Some(0x1111_2222_3333_4444), None).is_empty());
        // Leaf carries both albedo and normal -> remaps both differing slots
        let both = vec![("1111222233334444".to_string(), "aaaabbbbccccdddd".to_string())];
        assert_eq!(
            resolve_tex_remap_from_slots(&both, Some(0x5555_6666_7777_8888), Some(0x1234_5678_9abc_def0)),
            vec![
                (0x5555_6666_7777_8888, 0x1111_2222_3333_4444),
                (0x1234_5678_9abc_def0, 0xaaaa_bbbb_cccc_dddd),
            ]
        );
        // DrawableSlotMap stem fallback matches `_full` and base query identically
        let tu = crate::texusers::TexUsers {
            materials: vec![crate::texusers::Material {
                shader: "ped_standard".into(),
                slots: vec![
                    ("diffusetex".into(), 0x5555_6666_7777_8888),
                    ("bumptex".into(), 0x1234_5678_9abc_def0),
                ],
            }],
            models: vec![("packs.rpf@1000".into(), "testgarment_mr1_000_full".into())],
            by_texture: HashMap::new(),
            material_models: vec![vec![0]],
        };
        let smap = DrawableSlotMap::from_tex_users(&tu);
        assert_eq!(smap.lookup("testgarment_mr1_000_full"), (Some(0x5555_6666_7777_8888), Some(0x1234_5678_9abc_def0)));
        assert_eq!(smap.lookup("testgarment_mr1_000"), (Some(0x5555_6666_7777_8888), Some(0x1234_5678_9abc_def0)));
    }

    #[test]
    fn hex_prefix_search_barbershop_lookup_and_display_names() {
        let cat = synthetic_catalog();
        assert_eq!(parse_hex_id("0x00001001"), Some(0x0000_1001));
        assert_eq!(parse_hex_id("0X00001001"), Some(0x0000_1001));
        assert_eq!(parse_hex_id("00001001"), Some(0x0000_1001));
        assert_eq!(parse_hex_id("not_hex"), None);

        // `0x`-prefixed id search, label_hash search, decoration search, decimal id search
        assert_eq!(cat.filter(&ShopQuery { search: Some("0x00001001"), ..Default::default() }).len(), 1);
        assert_eq!(cat.filter(&ShopQuery { search: Some("0xCAFE0002"), ..Default::default() }).len(), 1);
        assert_eq!(cat.filter(&ShopQuery { search: Some("0xDEADBEEF"), ..Default::default() }).len(), 1);
        assert_eq!(cat.filter(&ShopQuery { search: Some("4097"), ..Default::default() }).len(), 1);

        // get_by_str handles hex, 0x-hex, and decimal
        assert_eq!(cat.get_by_str("0x00001001").map(|i| i.id.as_str()), Some("00001001"));
        assert_eq!(cat.get_by_str("00001002").map(|i| i.id.as_str()), Some("00001002"));
        assert_eq!(cat.get_by_str("4097").map(|i| i.id.as_str()), Some("00001001"));

        // display_name_for_drawable & display_name_for_item
        assert_eq!(cat.display_name_for_drawable("hairtest_mr1_001_cull_00"), Some("Short Wave"));
        assert_eq!(cat.display_name_for_drawable("jackettest_fr1_000"), Some("Racing Jacket Blue"));
        assert_eq!(cat.display_name_for_item("0x00001002"), Some("Short Wave"));

        // find_barbershop_by_name_or_regex
        assert_eq!(cat.find_barbershop_by_name_or_regex("Short Wave").len(), 1);
        assert_eq!(cat.find_barbershop_by_name_or_regex("short.*wave").len(), 1);
        assert_eq!(cat.find_barbershop_by_name_or_regex("0x00001002").len(), 1);
        assert!(cat.find_barbershop_by_name_or_regex("Racing Jacket").is_empty());

        // hair dye lookup
        assert_eq!(cat.hair_dye_label_for_colour_set(0x2233_4455), Some("Jet Black"));
        assert_eq!(cat.hair_dye_label_for_colour_set(0xdead_beef), None);

        // dialogue guard
        assert!(looks_like_dialogue("Move along. Go get a job."));
        assert!(!looks_like_dialogue("Short Wave"));
        assert!(!looks_like_dialogue("Bold Graphic! T-Shirt"));

        // `_undertshirt` twin stem lookup & `CatalogItem::to_look_part`
        assert_eq!(drawable_stem_key("chain_mr1_000_undertshirt"), "chain_mr1_000");
        let lp = cat.items[0].to_look_part(Path::new("")).expect("clothing item converts to LookPart");
        assert_eq!(lp.drawable, "jackettest_fr1_000_full");
        assert_eq!(lp.layer.as_deref(), Some("15793985"));
        assert_eq!(lp.hides, vec![("189c9bf8".into(), "00060000".into())]);
        assert_eq!(lp.hides_sub, vec![("189c9bf8".into(), 1, "00060001".into())]);
        assert_eq!(lp.rig_presets, vec!["dead1234".to_string()]);
        assert_eq!(lp.rig_asset_guids, vec!["1111222233334444".to_string()]);
        assert_eq!(lp.preset.as_deref(), Some("aabbccdd"));
        assert!(cat.items[2].to_look_part(Path::new("")).is_none(), "tattoo without drawable yields None");

        // Multi-state garment lookup, `to_look_part_for_state`, chain inheritance, and sibling fallback
        let open_lp = cat.items[0]
            .to_look_part_for_state(Path::new(""), Some("open"))
            .expect("open state converts to LookPart");
        assert_eq!(open_lp.drawable, "jackettest_fr1_000_regular_o_un_long_full");
        assert_eq!(open_lp.layer.as_deref(), Some("752a6eba"));
        assert_eq!(open_lp.hides, vec![("15793985".into(), "0000ffff".into())]);
        assert_eq!(open_lp.rig_presets, vec!["dead5678".to_string()]);
        assert_eq!(open_lp.preset.as_deref(), Some("aabbccdd"));

        // Secondary state drawable is indexed in `by_drawable_stem` so `states_for_drawable` finds it in O(1)
        let st_list = cat.states_for_drawable("jackettest_fr1_000_regular_o_un_long_full");
        assert_eq!(st_list.len(), 2);
        assert_eq!(find_state_in(&cat.items[0].states, "0x0000aa02").map(|s| s.label.as_str()), Some("Open · Untucked"));

        // `"open"` must prefer `"Open · Untucked"` over `"Half-Open · Untucked"` even when Half-Open is listed first
        let order_states = vec![
            CatalogItemState {
                state_id: "00000001".into(),
                label: "Closed · Tucked".into(),
                drawable: "shirttest_mr1_000_c_tu_full".into(),
                asset_guid: None,
                layer: None,
                hides: vec![],
                hides_sub: vec![],
                self_hide_mask: None,
                rig_presets: vec![],
                rig_asset_guids: vec![],
            },
            CatalogItemState {
                state_id: "00000002".into(),
                label: "Half-Open · Untucked".into(),
                drawable: "shirttest_mr1_000_h_un_full".into(),
                asset_guid: None,
                layer: None,
                hides: vec![],
                hides_sub: vec![],
                self_hide_mask: None,
                rig_presets: vec![],
                rig_asset_guids: vec![],
            },
            CatalogItemState {
                state_id: "00000003".into(),
                label: "Open · Untucked".into(),
                drawable: "shirttest_mr1_000_o_un_full".into(),
                asset_guid: None,
                layer: None,
                hides: vec![],
                hides_sub: vec![],
                self_hide_mask: None,
                rig_presets: vec![],
                rig_asset_guids: vec![],
            },
        ];
        assert_eq!(find_state_in(&order_states, "open").map(|s| s.drawable.as_str()), Some("shirttest_mr1_000_o_un_full"));
        assert_eq!(find_state_in(&order_states, "half").map(|s| s.drawable.as_str()), Some("shirttest_mr1_000_h_un_full"));
        assert_eq!(find_state_in(&order_states, "half open").map(|s| s.drawable.as_str()), Some("shirttest_mr1_000_h_un_full"));

        // Template chain inheritance of alternate states
        let parent_raw = RawWardrobeItem {
            id: 1,
            parent: 0,
            category: 0,
            preset: 0,
            palette: 0,
            tints: [255; 3],
            tags: vec![],
            asset_guid: 0x1001,
            albedo: 0,
            normal: 0,
            colour: None,
            layer: 0x1579_3985,
            hides: vec![],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            raw_states: vec![
                RawWardrobeState {
                    state_name: 0x1111_0001,
                    asset_guid: 0x1001,
                    albedo: 0,
                    normal: 0,
                    colour: None,
                    layer: 0x1579_3985,
                    hides: vec![(0x189c_9bf8, "00060000".into())],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                },
                RawWardrobeState {
                    state_name: 0x1111_0002,
                    asset_guid: 0x1002,
                    albedo: 0,
                    normal: 0,
                    colour: None,
                    layer: 0x752a_6eba,
                    hides: vec![(0x1579_3985, "0000ffff".into())],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                },
            ],
        };
        let child_raw = RawWardrobeItem {
            id: 2,
            parent: 1,
            category: 0,
            preset: 0xaabb,
            palette: 0,
            tints: [255; 3],
            tags: vec![],
            asset_guid: 0,
            albedo: 0,
            normal: 0,
            colour: None,
            layer: 0,
            hides: vec![],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            raw_states: vec![],
        };
        let mut gmap = HashMap::new();
        gmap.insert(0x1001, "shirttest_mr1_001_regular_c_oc_tu_short_full".to_string());
        gmap.insert(0x1002, "shirttest_mr1_001_regular_o_oc_un_short_full".to_string());
        let inherited = resolve_chain_states(
            &[&child_raw, &parent_raw],
            &gmap,
            Some("shirttest_mr1_001_regular_c_oc_tu_short_full"),
            &Some("15793985".into()),
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(inherited.len(), 2);
        assert_eq!(inherited[0].label, "Closed · Tucked");
        assert_eq!(inherited[1].label, "Open · Untucked");
        assert_eq!(inherited[1].layer.as_deref(), Some("752a6eba"));

        // Sibling-drawable fallback for character-specific garments outside the shop catalog
        let sibs = sibling_drawable_states(
            "hoodietest_mr1_009_regular_c_hd_long_full",
            [
                "hoodietest_mr1_009_regular_c_hd_long_full",
                "hoodietest_mr1_009_regular_c_hu_long_full",
                "hoodietest_mr1_009_regular_c_hd_long_cull_00",
                "hoodietest_mr1_010_regular_c_hd_long_full",
            ],
        );
        assert_eq!(sibs.len(), 2);
        assert_eq!(sibs[0].label, "Hood Down");
        assert_eq!(sibs[1].label, "Hood Up");
    }

    #[test]
    fn body_fit_filter_clean_labels_sleeve_states_and_multiword_search() {
        // 1. Structural `clean_drawable_label` preserves garment word on prefixed story/character assets.
        assert_eq!(
            clean_drawable_label("hero_story999_01_tshirthenleydemo_mr1_000_regular_oc_un_mid_full"),
            "tshirthenleydemo 000 oc"
        );
        assert_eq!(
            clean_drawable_label("cs_demo_jacketsuitdemo_mr1_000_regular_o_hl_long_full"),
            "jacketsuitdemo 000 o"
        );
        assert_eq!(
            clean_drawable_label("hero_story999_01_mr1_piercingdemo_000"),
            "piercingdemo 000"
        );
        assert_eq!(
            clean_drawable_label("jacketsuitdemo_mr1_000_slim_o_hl_long_full"),
            "jacketsuitdemo 000 o"
        );

        // 2. Sleeve garments label `_mid_` as `"Rolled / 3/4 Sleeves"`, while non-sleeve garments keep `"Mid"`.
        assert_eq!(
            garment_state_label("jacketsuitdemo_mr1_000_slim_o_hl_mid_full"),
            "Open · Rolled / 3/4 Sleeves"
        );
        assert_eq!(
            garment_state_label("hero_story999_01_tshirthenleydemo_mr1_000_regular_oc_un_mid_full"),
            "Open Collar · Untucked · Rolled / 3/4 Sleeves"
        );
        assert_eq!(
            garment_state_label("shortssportsdemo_mr1_000_regular_mw_mid_full"),
            "Mid-Waist · Mid"
        );
        assert_eq!(
            garment_state_label("hero_story999_01_hatcapdemo_mr1_000_regular_ws01_full"),
            "Backwards"
        );

        // 3. `resolve_chain_states` filters stray cross-character / cross-garment parent states.
        let mk_state = |state_name: u32, asset_guid: u64| RawWardrobeState {
            state_name,
            asset_guid,
            albedo: 0,
            normal: 0,
            colour: None,
            layer: 0x1111_2222,
            hides: vec![],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
        };
        let parent_raw = RawWardrobeItem {
            id: 10,
            parent: 0,
            category: 0,
            preset: 0,
            palette: 0,
            tints: [255; 3],
            tags: vec![],
            asset_guid: 0x2001,
            albedo: 0,
            normal: 0,
            colour: None,
            layer: 0x1111_2222,
            hides: vec![],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            raw_states: vec![
                mk_state(0x0000_0001, 0x2001),
                mk_state(0x0000_0002, 0x2002),
                mk_state(0x0000_0003, 0x2003),
                mk_state(0x0000_0004, 0x2004),
                mk_state(0x0000_0005, 0x2005), // stray cross-character template state
            ],
        };
        let mut gmap = HashMap::new();
        gmap.insert(0x2001, "jacketsuitdemo_mr1_000_slim_o_hl_long_full".into());
        gmap.insert(0x2002, "jacketsuitdemo_mr1_000_slim_c_hl_long_full".into());
        gmap.insert(0x2003, "jacketsuitdemo_mr1_000_slim_o_hl_mid_full".into());
        gmap.insert(0x2004, "jacketsuitdemo_mr1_000_slim_c_hl_mid_full".into());
        gmap.insert(0x2005, "cs_other_jacketsuitdemo_mr1_000_regular_o_hl_long_full".into());
        let resolved = resolve_chain_states(
            &[&parent_raw],
            &gmap,
            Some("jacketsuitdemo_mr1_000_slim_o_hl_long_full"),
            &Some("11112222".into()),
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(resolved.len(), 4, "stray cross-character state must be dropped");
        assert!(resolved.iter().all(|s| !s.drawable.starts_with("cs_other_")));
        assert_eq!(resolved[0].label, "Open · Long");
        assert_eq!(resolved[1].label, "Closed · Long");
        assert_eq!(resolved[2].label, "Open · Rolled / 3/4 Sleeves");
        assert_eq!(resolved[3].label, "Closed · Rolled / 3/4 Sleeves");

        // 4. Body-fit code filtering (`mr1`/`fr1`) + multi-word AND search across states & colour_tag.
        let mut cat = ShopCatalog {
            version: VERSION,
            items: vec![
                CatalogItem {
                    id: "00002001".into(),
                    id_hash: 0x0000_2001,
                    kind: CatalogKind::Clothing,
                    label: "Single Breasted Blazer".into(),
                    label_hash: Some("11110001".into()),
                    slot: "Tops".into(),
                    category: Some("jackets".into()),
                    fit: "male".into(),
                    drawable: Some("jacketsuitdemo_mr1_000_slim_o_hl_long_full".into()),
                    asset_guid: None,
                    styling: Some(ItemStyling {
                        colour_tag: Some("green".into()),
                        ..Default::default()
                    }),
                    grooms: vec![],
                    texture: None,
                    textures: vec![],
                    price: Some(450),
                    stores: vec![],
                    shop_types: vec![],
                    menu_categories: vec![],
                    layer: Some("11112222".into()),
                    hides: vec![],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    states: resolved,
                },
                CatalogItem {
                    id: "00002002".into(),
                    id_hash: 0x0000_2002,
                    kind: CatalogKind::Clothing,
                    label: "Henley Top".into(),
                    label_hash: Some("11110002".into()),
                    slot: "Tops".into(),
                    category: Some("shirts".into()),
                    fit: "male".into(),
                    drawable: Some("hero_story999_01_tshirthenleydemo_mr1_000_regular_oc_un_mid_full".into()),
                    asset_guid: None,
                    styling: Some(ItemStyling {
                        colour_tag: Some("cream".into()),
                        ..Default::default()
                    }),
                    grooms: vec![],
                    texture: None,
                    textures: vec![],
                    price: Some(85),
                    stores: vec![],
                    shop_types: vec![],
                    menu_categories: vec![],
                    layer: Some("33334444".into()),
                    hides: vec![],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    states: vec![],
                },
                CatalogItem {
                    id: "00002003".into(),
                    id_hash: 0x0000_2003,
                    kind: CatalogKind::Clothing,
                    label: "Heavy Work Jacket".into(),
                    label_hash: None,
                    slot: "Tops".into(),
                    category: Some("jackets".into()),
                    fit: "male".into(),
                    drawable: Some("jacketworkdemo_mb1_000_regular_o_hl_long_full".into()),
                    asset_guid: None,
                    styling: None,
                    grooms: vec![],
                    texture: None,
                    textures: vec![],
                    price: None,
                    stores: vec![],
                    shop_types: vec![],
                    menu_categories: vec![],
                    layer: None,
                    hides: vec![],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    states: vec![],
                },
                CatalogItem {
                    id: "00002004".into(),
                    id_hash: 0x0000_2004,
                    kind: CatalogKind::Clothing,
                    label: "Tailored Blazer".into(),
                    label_hash: None,
                    slot: "Tops".into(),
                    category: Some("jackets".into()),
                    fit: "female".into(),
                    drawable: Some("jacketsuitdemo_fr1_000_slim_o_hl_long_full".into()),
                    asset_guid: None,
                    styling: None,
                    grooms: vec![],
                    texture: None,
                    textures: vec![],
                    price: None,
                    stores: vec![],
                    shop_types: vec![],
                    menu_categories: vec![],
                    layer: None,
                    hides: vec![],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    states: vec![],
                },
                CatalogItem {
                    id: "00002005".into(),
                    id_hash: 0x0000_2005,
                    kind: CatalogKind::Clothing,
                    label: "Round Sunglasses".into(),
                    label_hash: None,
                    slot: "Accessories".into(),
                    category: Some("glasses".into()),
                    fit: "unisex".into(),
                    drawable: Some("glassesrounddemo_000_full".into()),
                    asset_guid: None,
                    styling: None,
                    grooms: vec![],
                    texture: None,
                    textures: vec![],
                    price: None,
                    stores: vec![],
                    shop_types: vec![],
                    menu_categories: vec![],
                    layer: None,
                    hides: vec![],
                    hides_sub: vec![],
                    rig_presets: vec![],
                    rig_asset_guids: vec![],
                    states: vec![],
                },
            ],
            ..Default::default()
        };
        cat = cat.indexed();

        // Body-fit `mr1` includes `mr1` clothing + unisex accessories, excludes `mb1` and `fr1`.
        let mr1_ids: Vec<&str> = cat
            .filter(&ShopQuery { fit: Some("mr1"), ..Default::default() })
            .into_iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(mr1_ids, vec!["00002001", "00002002", "00002005"]);

        // Body-fit `fr1` includes `fr1` clothing + unisex accessories, excludes `mr1` and `mb1`.
        let fr1_ids: Vec<&str> = cat
            .filter(&ShopQuery { fit: Some("fr1"), ..Default::default() })
            .into_iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(fr1_ids, vec!["00002004", "00002005"]);

        // Legacy gender bucket `male` still returns all `male` items (`mr1` + `mb1`, excluding unisex).
        let male_ids: Vec<&str> = cat
            .filter(&ShopQuery { fit: Some("male"), ..Default::default() })
            .into_iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(male_ids, vec!["00002001", "00002002", "00002003"]);

        // Multi-word AND search across label, drawable, colour_tag, and states!
        assert_eq!(
            cat.filter(&ShopQuery { fit: Some("mr1"), search: Some("green blazer"), ..Default::default() })
                .into_iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["00002001"]
        );
        assert_eq!(
            cat.filter(&ShopQuery { fit: Some("mr1"), search: Some("suit jacket"), ..Default::default() })
                .into_iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["00002001"]
        );
        assert_eq!(
            cat.filter(&ShopQuery { fit: Some("mr1"), search: Some("rolled blazer"), ..Default::default() })
                .into_iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["00002001"]
        );
        assert_eq!(
            cat.filter(&ShopQuery { fit: Some("mr1"), search: Some("cream henley"), ..Default::default() })
                .into_iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["00002002"]
        );
        assert!(cat
            .filter(&ShopQuery { fit: Some("mr1"), search: Some("red blazer"), ..Default::default() })
            .is_empty());
    }

    #[test]
    fn resolve_chain_states_preserves_same_drawable_self_cull_and_single_state_masks() {
        assert_eq!(SELF_HIDE_LAYER_HEX, crate::pedlook::SELF_HIDE_LAYER);
        let self_layer_u32 = 0x2758_22c4u32;
        let mask_a = "000000000000000000000000000000000000000000000000000000000000000f";
        let mask_b = "00000000000000000000000000000000000000000000000000000000000000f0";
        let mask_c = "0000000000000000000000000000000000000000000000000000000000000f00";
        let mask_zero = "0000000000000000000000000000000000000000000000000000000000000000";

        let raw_state = |name: u32, guid: u64, hides: Vec<(u32, String)>| RawWardrobeState {
            state_name: name,
            asset_guid: guid,
            albedo: 0,
            normal: 0,
            colour: None,
            layer: 0x0000_1234,
            hides,
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
        };
        let raw_item = |id: u32, parent: u32, raw_states: Vec<RawWardrobeState>| RawWardrobeItem {
            id,
            parent,
            category: 0,
            preset: 0,
            palette: 0,
            tints: [255; 3],
            tags: vec![],
            asset_guid: 0,
            albedo: 0,
            normal: 0,
            colour: None,
            layer: 0,
            hides: vec![],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            raw_states,
        };

        let mut g2d = HashMap::new();
        g2d.insert(0xaa01u64, "maskdemo_mr1_000_hc_un_full".to_string());
        g2d.insert(0xaa02u64, "maskdemo_mr1_000_hc_un_alt_00".to_string());

        // Parent template defines distinct `275822c4` self-cull masks per `StateName`;
        // leaf overrides `Asset.Drawable` to the same drawable across 4 states
        // (including 1 duplicate mask that must collapse) plus 1 sibling `_alt_00`.
        let parent = raw_item(
            1,
            0,
            vec![
                raw_state(0x0000_aa01, 0x9999, vec![(self_layer_u32, mask_a.into())]),
                raw_state(0x0000_aa02, 0x9999, vec![(self_layer_u32, mask_b.into())]),
                raw_state(0x0000_aa03, 0x9999, vec![(self_layer_u32, mask_c.into())]),
                raw_state(0x0000_aa04, 0x9999, vec![(self_layer_u32, mask_b.into())]),
                raw_state(0x0000_bb01, 0x9998, vec![(self_layer_u32, mask_a.into())]),
            ],
        );
        let leaf = raw_item(
            2,
            1,
            vec![
                raw_state(0x0000_aa02, 0xaa01, vec![]),
                raw_state(0x0000_aa01, 0xaa01, vec![]),
                raw_state(0x0000_aa03, 0xaa01, vec![]),
                raw_state(0x0000_aa04, 0xaa01, vec![]),
                raw_state(0x0000_bb01, 0xaa02, vec![]),
            ],
        );
        let base_hides = vec![(SELF_HIDE_LAYER_HEX.into(), mask_a.into())];
        let states = resolve_chain_states(
            &[&leaf, &parent],
            &g2d,
            Some("maskdemo_mr1_000_hc_un_full"),
            &None,
            &base_hides,
            &[],
            &[],
            &[],
        );
        assert_eq!(states.len(), 4, "3 unique self-hide masks on _full + 1 _alt_00");
        assert_eq!(states[0].state_id, "0000aa01", "base state matching base self-hide mask stays at index 0");
        assert_eq!(states[0].self_hide_mask.as_deref(), Some(mask_a));
        assert_eq!(states[1].self_hide_mask.as_deref(), Some(mask_b));
        assert_eq!(states[2].self_hide_mask.as_deref(), Some(mask_c));
        assert_eq!(states[3].drawable, "maskdemo_mr1_000_hc_un_alt_00");
        assert_eq!(states[3].self_hide_mask.as_deref(), Some(mask_a));
        // Every state must have a distinct label even with mixed `_full` + `_alt_00`.
        let unique_labels: HashSet<&str> = states.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(unique_labels.len(), states.len());

        // Single-state item WITH a non-zero `0x2758_22c4` self-hide mask is retained.
        let single_masked = raw_item(
            10,
            0,
            vec![raw_state(
                0x0000_aa01,
                0xaa01,
                vec![(self_layer_u32, mask_b.into())],
            )],
        );
        let kept_single = resolve_chain_states(
            &[&single_masked],
            &g2d,
            Some("maskdemo_mr1_000_hc_un_full"),
            &None,
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(kept_single.len(), 1);
        assert_eq!(kept_single[0].state_id, "0000aa01");
        assert_eq!(kept_single[0].self_hide_mask.as_deref(), Some(mask_b));
        assert_eq!(kept_single[0].effective_self_hide_mask(), Some(mask_b));

        // Single-state item with all-zero (or absent) self-hide mask still collapses to empty.
        let single_zero = raw_item(
            11,
            0,
            vec![raw_state(
                0x0000_aa01,
                0xaa01,
                vec![(self_layer_u32, mask_zero.into())],
            )],
        );
        assert!(resolve_chain_states(
            &[&single_zero],
            &g2d,
            Some("maskdemo_mr1_000_hc_un_full"),
            &None,
            &[],
            &[],
            &[],
            &[],
        )
        .is_empty());

        // Catalog lookup surfaces single-state self-cull items via both `states_for_drawable`
        // and `states_for_drawable_with_fallback`, and `to_look_part_for_state` carries `state`.
        let item_single = CatalogItem {
            id: "00009901".into(),
            id_hash: 0x9901,
            kind: CatalogKind::Clothing,
            label: "Demo Mask".into(),
            label_hash: None,
            slot: "Masks".into(),
            category: Some("masks".into()),
            fit: "male".into(),
            drawable: Some("maskdemo_mr1_000_hc_un_full".into()),
            asset_guid: Some("000000000000aa01".into()),
            styling: None,
            grooms: vec![],
            texture: None,
            textures: vec![],
            price: None,
            stores: vec![],
            shop_types: vec![],
            menu_categories: vec![],
            layer: None,
            hides: vec![(SELF_HIDE_LAYER_HEX.into(), mask_b.into())],
            hides_sub: vec![],
            rig_presets: vec![],
            rig_asset_guids: vec![],
            states: kept_single,
        };
        let cat = ShopCatalog {
            version: VERSION,
            items: vec![item_single],
            ..Default::default()
        }
        .indexed();
        assert_eq!(cat.states_for_drawable("maskdemo_mr1_000_hc_un_full").len(), 1);
        let fb = cat.states_for_drawable_with_fallback(
            "maskdemo_mr1_000_hc_un_full",
            ["maskdemo_mr1_000_hc_un_full"],
        );
        assert_eq!(fb.len(), 1);
        assert_eq!(fb[0].self_hide_mask.as_deref(), Some(mask_b));

        let lp = cat.items[0]
            .to_look_part_for_state(Path::new(""), Some("0x0000aa01"))
            .expect("look part");
        assert_eq!(lp.state.as_deref(), Some("0000aa01"));
        assert_eq!(extract_self_hide_mask(&lp.hides).as_deref(), Some(mask_b));
    }
}
