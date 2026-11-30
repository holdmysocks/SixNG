//! Procedural dispatch & pursuit commentary speech grammar decoder (`0x32fe61ed` PSOs).
//!
//! Retail `data.rpf` stores compositional radio-speech grammars as PSO files
//! rooted at struct `0x32fe61ed`. Each grammar defines:
//! - `0x37b7cb6e` (`0x73` flat hash map): dynamic variable slot definitions
//!   (`0x769854a1`), keyed by `joaat(slot_name)`.
//! - `0x36df050a` (`0x73` flat hash map): grammar rules (`0xc80da1b3`), keyed by
//!   `joaat(rule_name)`. Each rule is either a broadcast/event template set
//!   (`0x62a51887 == false`) or a keyed variable substitution table
//!   (`0x62a51887 == true`) carrying a `0x71` map (`0xb8e83cac`) from
//!   `joaat(variant_key)` to a 0-based index into its line array (`0x40b6e5b9`).
//! - `0xc0ffa47d` template lines: an ordered sequence of `0x8be39ce2` token
//!   parts (`0x7eaf720a` `Parts`, each either a literal `0x44` `atString` at
//!   `0x2e026272` or a recursive slot reference hash at `0x7ebe7eb6`) plus
//!   `0xf084b8be` listing the slot hashes required to render that line.
//! - `0x0d826399`: ordered array of top-level broadcast trigger names.
//! - `0xdb2e7e0d` (`GlobalLines`): optional array of global fallback lines.

use crate::game::ArchiveInfo;
use crate::meta7a::{field_name, joaat};
use crate::pso::{self, Pso};
use crate::scan;
use anyhow::Result;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

/// Low 32-bit hash of the root struct for procedural dispatch/commentary speech grammars.
pub const DISPATCH_ROOT: u32 = 0x32fe_61ed;

const FIELD_SLOTS: u32 = 0x37b7_cb6e;
const FIELD_RULES: u32 = 0x36df_050a;
const FIELD_ROOT_EVENTS: u32 = 0x0d82_6399;
const FIELD_GLOBAL_LINES: u32 = 0xdb2e_7e0d;

const SLOT_NAME: u32 = 0x5aa5_9cd2;
const SLOT_FLAG: u32 = 0xefeb_7523;
const SLOT_PARAM: u32 = 0x5390_4484;
const SLOT_EXTRA_HASH: u32 = 0xd754_4b5e;

const RULE_IS_LOOKUP: u32 = 0x62a5_1887;
const RULE_NAME: u32 = 0xacec_22be;
const RULE_LINES: u32 = 0x40b6_e5b9;
const RULE_LOOKUP_MAP: u32 = 0xb8e8_3cac;

const LINE_PARTS: u32 = 0x7eaf_720a;
const LINE_REQUIRED_SLOTS: u32 = 0xf084_b8be;

const PART_TEXT: u32 = 0x2e02_6272;
const PART_SLOT_HASH: u32 = 0x7ebe_7eb6;

const MAP_KEY: u32 = 0x6098_a50e;
const MAP_ITEM: u32 = 0x063f_a3f2;

/// One dynamic variable slot declared in a procedural speech grammar.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeechSlot {
    pub key_hash: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flag: bool,
    #[serde(default, skip_serializing_if = "is_neg_one")]
    pub param: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_hash: Option<String>,
}

fn is_neg_one(v: &i32) -> bool {
    *v == -1
}

/// One token in a compositional speech template: literal text or a variable slot reference.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TemplatePart {
    Literal { text: String },
    Slot { slot_hash: String, slot_name: Option<String> },
}

/// One compositional sentence template (`0xc0ffa47d`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeechTemplate {
    /// Human-readable rendered template with `{slot_name}` placeholders.
    pub template: String,
    pub parts: Vec<TemplatePart>,
    /// Slot names (or hex hashes when unresolved) listed in `0xf084b8be`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_slots: Vec<String>,
}

/// One keyed variant mapping inside a substitution-table rule (`0xb8e83cac`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LookupEntry {
    pub key_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_name: Option<String>,
    pub line_index: u32,
}

/// One grammar rule (`0xc80da1b3`): either a broadcast event or a variable substitution table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeechRule {
    pub key_hash: String,
    pub name: String,
    pub is_lookup_table: bool,
    pub lines: Vec<SpeechTemplate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lookup_map: Vec<LookupEntry>,
}

/// One decoded `0x32fe61ed` procedural speech grammar PSO file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchGrammar {
    pub entry_id: String,
    pub offset: u64,
    pub slot_count: usize,
    pub rule_count: usize,
    pub lookup_table_count: usize,
    pub event_rule_count: usize,
    pub root_event_count: usize,
    pub template_count: usize,
    pub part_count: usize,
    pub lookup_entry_count: usize,
    pub lookup_keys_resolved: usize,
    pub slots: Vec<SpeechSlot>,
    pub root_events: Vec<String>,
    pub rules: Vec<SpeechRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global_lines: Vec<SpeechTemplate>,
}

/// Summary totals across all decoded speech grammar files in an archive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DispatchSummary {
    pub pso_scanned: usize,
    pub grammars_decoded: usize,
    pub slots: usize,
    pub rules: usize,
    pub lookup_tables: usize,
    pub event_rules: usize,
    pub root_events: usize,
    pub templates: usize,
    pub parts: usize,
    pub lookup_entries: usize,
    pub lookup_keys_resolved: usize,
}

/// Full archive extraction result for `sixng dispatch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchCatalog {
    pub archive: String,
    pub summary: DispatchSummary,
    pub grammars: Vec<DispatchGrammar>,
}

fn hex32(v: u32) -> String {
    format!("{v:08x}")
}

fn as_u32(v: Option<&Value>) -> u32 {
    v.and_then(|x| x.as_u64()).unwrap_or(0) as u32
}

fn decode_template(v: &Value, slot_names: &HashMap<u32, String>) -> SpeechTemplate {
    let k_parts = field_name(LINE_PARTS);
    let k_req = field_name(LINE_REQUIRED_SLOTS);
    let k_text = field_name(PART_TEXT);
    let k_slot = field_name(PART_SLOT_HASH);

    let mut parts = Vec::new();
    let mut rendered = String::new();
    for pv in v.get(&k_parts).and_then(|x| x.as_array()).into_iter().flatten() {
        let text = pv.get(&k_text).and_then(|x| x.as_str()).unwrap_or("");
        let sh = as_u32(pv.get(&k_slot));
        if sh != 0 {
            let sname = slot_names.get(&sh).cloned();
            rendered.push('{');
            rendered.push_str(sname.as_deref().unwrap_or(&hex32(sh)));
            rendered.push('}');
            parts.push(TemplatePart::Slot { slot_hash: hex32(sh), slot_name: sname });
        }
        if !text.is_empty() {
            rendered.push_str(text);
            parts.push(TemplatePart::Literal { text: text.to_string() });
        }
    }

    let required_slots = v
        .get(&k_req)
        .and_then(|x| x.as_array())
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_u64().map(|n| n as u32))
        .map(|h| slot_names.get(&h).cloned().unwrap_or_else(|| hex32(h)))
        .collect();

    SpeechTemplate { template: rendered, parts, required_slots }
}

/// Decode a single `0x32fe61ed` PSO into a [`DispatchGrammar`].
pub fn decode_pso(entry_id: &str, offset: u64, pso: &Pso) -> Option<DispatchGrammar> {
    let root_blk = pso.root?;
    let (rh, _, _) = *pso.blocks.get(root_blk.checked_sub(1)?)?;
    if rh != DISPATCH_ROOT {
        return None;
    }
    let root = pso.root_json(0)?;

    let k_slots = field_name(FIELD_SLOTS);
    let k_rules = field_name(FIELD_RULES);
    let k_root_events = field_name(FIELD_ROOT_EVENTS);
    let k_global = field_name(FIELD_GLOBAL_LINES);

    let k_slot_name = field_name(SLOT_NAME);
    let k_slot_flag = field_name(SLOT_FLAG);
    let k_slot_param = field_name(SLOT_PARAM);
    let k_slot_extra = field_name(SLOT_EXTRA_HASH);

    let k_rule_lookup = field_name(RULE_IS_LOOKUP);
    let k_rule_name = field_name(RULE_NAME);
    let k_rule_lines = field_name(RULE_LINES);
    let k_rule_map = field_name(RULE_LOOKUP_MAP);

    let k_map_key = field_name(MAP_KEY);
    let k_map_item = field_name(MAP_ITEM);

    // 1. Decode slot definitions.
    let mut slots = Vec::new();
    let mut slot_names: HashMap<u32, String> = HashMap::new();
    let mut hash_dict: HashMap<u32, String> = HashMap::new();

    for entry in root.get(&k_slots).and_then(|x| x.as_array()).into_iter().flatten() {
        let key = as_u32(entry.get("key"));
        let Some(val) = entry.get("value") else { continue };
        let name = val.get(&k_slot_name).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let flag = val.get(&k_slot_flag).and_then(|x| x.as_bool()).unwrap_or(false);
        let param = val.get(&k_slot_param).and_then(|x| x.as_i64()).unwrap_or(-1) as i32;
        let extra = as_u32(val.get(&k_slot_extra));
        if !name.is_empty() {
            slot_names.insert(key, name.clone());
            hash_dict.insert(joaat(&name), name.clone());
        }
        slots.push(SpeechSlot {
            key_hash: hex32(key),
            name,
            flag,
            param,
            extra_hash: (extra != 0).then(|| hex32(extra)),
        });
    }
    slots.sort_by(|a, b| a.name.cmp(&b.name).then(a.key_hash.cmp(&b.key_hash)));

    // 2. Decode root events list.
    let root_events: Vec<String> = root
        .get(&k_root_events)
        .and_then(|x| x.as_array())
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    for ev in &root_events {
        hash_dict.entry(joaat(ev)).or_insert_with(|| ev.clone());
    }

    // 3. First pass over rules to populate the local hash dictionary with rule
    // names and single-literal line values (used to resolve lookup-table keys).
    let raw_rules = root.get(&k_rules).and_then(|x| x.as_array()).map(|a| a.as_slice()).unwrap_or(&[]);
    for entry in raw_rules {
        let key = as_u32(entry.get("key"));
        let Some(val) = entry.get("value") else { continue };
        if let Some(name) = val.get(&k_rule_name).and_then(|x| x.as_str()) {
            if !name.is_empty() {
                slot_names.entry(key).or_insert_with(|| name.to_string());
                hash_dict.entry(joaat(name)).or_insert_with(|| name.to_string());
            }
        }
    }

    // 4. Decode all rules & templates.
    let mut rules = Vec::with_capacity(raw_rules.len());
    for entry in raw_rules {
        let key = as_u32(entry.get("key"));
        let Some(val) = entry.get("value") else { continue };
        let name = val.get(&k_rule_name).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let is_lookup_table = val.get(&k_rule_lookup).and_then(|x| x.as_bool()).unwrap_or(false);
        let lines: Vec<SpeechTemplate> = val
            .get(&k_rule_lines)
            .and_then(|x| x.as_array())
            .into_iter()
            .flatten()
            .map(|lv| decode_template(lv, &slot_names))
            .collect();

        // Register literal line outputs in hash_dict (in lookup tables, a variant
        // key frequently matches the exact lowercase text of its target line).
        for line in &lines {
            let trimmed = line.template.trim();
            if !trimmed.is_empty() && !trimmed.contains('{') {
                hash_dict.entry(joaat(trimmed)).or_insert_with(|| trimmed.to_string());
            }
        }

        let mut lookup_map: Vec<LookupEntry> = val
            .get(&k_rule_map)
            .and_then(|x| x.as_array())
            .into_iter()
            .flatten()
            .map(|mv| {
                let mk = as_u32(mv.get(&k_map_key));
                let idx = as_u32(mv.get(&k_map_item));
                LookupEntry { key_hash: hex32(mk), key_name: None, line_index: idx }
            })
            .collect();
        lookup_map.sort_by(|a, b| a.line_index.cmp(&b.line_index).then(a.key_hash.cmp(&b.key_hash)));

        rules.push(SpeechRule {
            key_hash: hex32(key),
            name,
            is_lookup_table,
            lines,
            lookup_map,
        });
    }

    // Resolve lookup-table key hashes against the complete grammar dictionary.
    let mut lookup_keys_resolved = 0usize;
    for rule in &mut rules {
        for ent in &mut rule.lookup_map {
            if let Ok(h) = u32::from_str_radix(&ent.key_hash, 16) {
                if let Some(nm) = hash_dict.get(&h) {
                    ent.key_name = Some(nm.clone());
                    lookup_keys_resolved += 1;
                }
            }
        }
    }
    rules.sort_by(|a, b| a.is_lookup_table.cmp(&b.is_lookup_table).then(a.name.cmp(&b.name)).then(a.key_hash.cmp(&b.key_hash)));

    // 5. Optional global lines.
    let global_lines: Vec<SpeechTemplate> = root
        .get(&k_global)
        .and_then(|x| x.as_array())
        .into_iter()
        .flatten()
        .map(|lv| decode_template(lv, &slot_names))
        .collect();

    let lookup_table_count = rules.iter().filter(|r| r.is_lookup_table).count();
    let event_rule_count = rules.len() - lookup_table_count;
    let template_count = rules.iter().map(|r| r.lines.len()).sum::<usize>() + global_lines.len();
    let part_count = rules.iter().flat_map(|r| r.lines.iter()).map(|l| l.parts.len()).sum::<usize>()
        + global_lines.iter().map(|l| l.parts.len()).sum::<usize>();
    let lookup_entry_count = rules.iter().map(|r| r.lookup_map.len()).sum();

    Some(DispatchGrammar {
        entry_id: entry_id.to_string(),
        offset,
        slot_count: slots.len(),
        rule_count: rules.len(),
        lookup_table_count,
        event_rule_count,
        root_event_count: root_events.len(),
        template_count,
        part_count,
        lookup_entry_count,
        lookup_keys_resolved,
        slots,
        root_events,
        rules,
        global_lines,
    })
}

/// Scan every PSO in an archive (typically `data.rpf`) and decode all `0x32fe61ed`
/// procedural dispatch / pursuit commentary speech grammars.
pub fn extract_from_archive(work: &Path, archive: &ArchiveInfo) -> Result<DispatchCatalog> {
    let ix = scan::load_index(&scan::index_path(&work.join("index"), &archive.id))?;
    let psos: Vec<&scan::Entry> = ix.entries.iter().filter(|e| e.kind == crate::classify::Kind::Pso).collect();
    let mut grammars: Vec<DispatchGrammar> = psos
        .par_iter()
        .filter_map(|e| {
            let raw = scan::read_entry(&archive.path, e).ok()?;
            let parsed = pso::parse(&raw)?;
            decode_pso(&e.id, e.off, &parsed)
        })
        .collect();
    grammars.sort_by_key(|g| g.offset);

    let mut summary = DispatchSummary {
        pso_scanned: psos.len(),
        grammars_decoded: grammars.len(),
        ..Default::default()
    };
    for g in &grammars {
        summary.slots += g.slot_count;
        summary.rules += g.rule_count;
        summary.lookup_tables += g.lookup_table_count;
        summary.event_rules += g.event_rule_count;
        summary.root_events += g.root_event_count;
        summary.templates += g.template_count;
        summary.parts += g.part_count;
        summary.lookup_entries += g.lookup_entry_count;
        summary.lookup_keys_resolved += g.lookup_keys_resolved;
    }

    Ok(DispatchCatalog { archive: archive.id.clone(), summary, grammars })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sso(buf: &mut [u8], off: usize, s: &str) {
        let b = s.as_bytes();
        assert!(b.len() <= 15);
        buf[off..off + b.len()].copy_from_slice(b);
        buf[off + 15] = 0x80 | (b.len() as u8);
    }

    fn write_heap_str(buf: &mut [u8], off: usize, blk: u64, pool_off: u64, len: u16) {
        let ptr = (pool_off << 20) | blk;
        buf[off..off + 8].copy_from_slice(&ptr.to_le_bytes());
        buf[off + 8..off + 10].copy_from_slice(&len.to_le_bytes());
    }

    #[test]
    fn decodes_synthetic_dispatch_grammar_pso() {
        // Synthetic 0x32fe61ed PSO with:
        // - 1 slot ("unit_kind")
        // - 2 rules:
        //   1. lookup table "unit_kind" mapping joaat("alpha") -> 0 ("alpha"), joaat("bravo") -> 1 ("bravo")
        //   2. event rule "event: sample alert" with template "{unit_kind} status confirmed over radio."
        let slot_h = joaat("unit_kind");
        let event_h = joaat("event: sample alert");
        let alpha_h = joaat("alpha");
        let bravo_h = joaat("bravo");

        // Block 1 (0x10): heap string pool
        let s_event = b"event: sample alert\0";
        let s_tail = b" status confirmed over radio.\0";
        let mut b1 = Vec::new();
        let off_event = 0u64;
        b1.extend_from_slice(s_event);
        let off_tail = b1.len() as u64;
        b1.extend_from_slice(s_tail);

        // Block 2 (0x8be39ce2, 24 bytes each): 4 parts
        // [0]: literal "alpha" (SSO)
        // [1]: literal "bravo" (SSO)
        // [2]: slot {unit_kind}
        // [3]: literal " status confirmed over radio." (heap)
        let mut b2 = vec![0u8; 4 * 24];
        write_sso(&mut b2, 0, "alpha");
        write_sso(&mut b2, 24, "bravo");
        b2[48 + 16..48 + 20].copy_from_slice(&slot_h.to_le_bytes());
        write_heap_str(&mut b2, 72, 1, off_tail, (s_tail.len() - 1) as u16);

        // Block 3 (0x15, u32 required slots): [slot_h]
        let mut b3 = Vec::new();
        b3.extend_from_slice(&slot_h.to_le_bytes());

        // Block 4 (0xc0ffa47d, 32 bytes each): 3 lines
        // [0]: parts = b2[0..1], req = empty
        // [1]: parts = b2[1..2], req = empty
        // [2]: parts = b2[2..4], req = b3[0..1]
        let mut b4 = vec![0u8; 3 * 32];
        let set_arr = |buf: &mut [u8], off: usize, blk: u64, boff: u64, len: u16| {
            let ptr = (boff << 20) | blk;
            buf[off..off + 8].copy_from_slice(&ptr.to_le_bytes());
            buf[off + 8..off + 10].copy_from_slice(&len.to_le_bytes());
            buf[off + 10..off + 12].copy_from_slice(&len.to_le_bytes());
        };
        set_arr(&mut b4, 0, 2, 0, 1);
        set_arr(&mut b4, 32, 2, 24, 1);
        set_arr(&mut b4, 64, 2, 48, 2);
        set_arr(&mut b4, 64 + 16, 3, 0, 1);

        // Block 5 (0x102, 8 bytes each): lookup map entries for "unit_kind"
        let mut b5 = Vec::new();
        b5.extend_from_slice(&alpha_h.to_le_bytes());
        b5.extend_from_slice(&0u32.to_le_bytes());
        b5.extend_from_slice(&bravo_h.to_le_bytes());
        b5.extend_from_slice(&1u32.to_le_bytes());

        // Block 6 (0x100, 40 bytes each): slot map capacity 2, 1 occupied at index 1
        let mut b6 = vec![0u8; 2 * 40];
        b6[40..44].copy_from_slice(&slot_h.to_le_bytes());
        write_sso(&mut b6, 48, "unit_kind");
        b6[48 + 20..48 + 24].copy_from_slice(&(-1i32).to_le_bytes());

        // Block 7 (0x101, 72 bytes each): rule map capacity 4, 2 occupied
        let mut b7 = vec![0u8; 4 * 72];
        // Entry 0: lookup table "unit_kind"
        b7[0..4].copy_from_slice(&slot_h.to_le_bytes());
        b7[8] = 1; // is_lookup_table
        write_sso(&mut b7, 16, "unit_kind");
        set_arr(&mut b7, 32, 4, 0, 2);
        // 0x71 map at struct+0x28 => entry+48: u64 1, u64 ptr(blk5,0), u16 2, u16 2
        b7[48..56].copy_from_slice(&1u64.to_le_bytes());
        b7[56..64].copy_from_slice(&5u64.to_le_bytes());
        b7[64..66].copy_from_slice(&2u16.to_le_bytes());
        b7[66..68].copy_from_slice(&2u16.to_le_bytes());

        // Entry 2: event rule "event: sample alert"
        let r2 = 2 * 72;
        b7[r2..r2 + 4].copy_from_slice(&event_h.to_le_bytes());
        b7[r2 + 8] = 0;
        write_heap_str(&mut b7, r2 + 16, 1, off_event, (s_event.len() - 1) as u16);
        set_arr(&mut b7, r2 + 32, 4, 64, 1);

        // Block 8 (0x44, 16 bytes): root_events = ["event: sample alert"]
        let mut b8 = vec![0u8; 16];
        write_heap_str(&mut b8, 0, 1, off_event, (s_event.len() - 1) as u16);

        // Block 9 (DISPATCH_ROOT, 64 bytes)
        let mut b9 = vec![0u8; 64];
        b9[0..4].copy_from_slice(&2u32.to_le_bytes());
        b9[4..8].copy_from_slice(&1u32.to_le_bytes());
        b9[8..16].copy_from_slice(&6u64.to_le_bytes());
        b9[16..20].copy_from_slice(&4u32.to_le_bytes());
        b9[20..24].copy_from_slice(&2u32.to_le_bytes());
        b9[24..32].copy_from_slice(&7u64.to_le_bytes());
        set_arr(&mut b9, 32, 8, 0, 1);

        // Assemble PSIN + LSCH + LRSC sections.
        let blocks_raw: Vec<(u32, Vec<u8>)> = vec![
            (0x10, b1),
            (0x8be3_9ce2, b2),
            (0x15, b3),
            (0xc0ff_a47d, b4),
            (0x102, b5),
            (0x100, b6),
            (0x101, b7),
            (0x44, b8),
            (DISPATCH_ROOT, b9),
        ];

        let mut psin = Vec::new();
        for (h, data) in &blocks_raw {
            psin.extend_from_slice(&h.to_le_bytes());
            psin.extend_from_slice(&(data.len() as u32).to_le_bytes());
            psin.extend_from_slice(&[0xaa; 8]);
        }
        for (_, data) in &blocks_raw {
            // PSIN offsets are relative to the start of PSIN (which adds +8 for magic+size).
            let cur = 8 + psin.len();
            let pad = ((cur + 15) & !15) - cur;
            psin.resize(psin.len() + pad, 0);
            psin.extend_from_slice(data);
        }

        let mem = |h: u32, off: u32, ty: u8, r: u16, extra: u32| -> [u8; 16] {
            let mut b = [0u8; 16];
            b[0..4].copy_from_slice(&h.to_le_bytes());
            b[4..8].copy_from_slice(&off.to_le_bytes());
            b[8] = ty;
            b[10..12].copy_from_slice(&r.to_le_bytes());
            b[12..16].copy_from_slice(&extra.to_le_bytes());
            b
        };

        let sdefs: Vec<(u64, u32, Vec<[u8; 16]>)> = vec![
            (
                DISPATCH_ROOT as u64,
                64,
                vec![
                    mem(FIELD_SLOTS, 0, 0x73, 0, 0),
                    mem(FIELD_RULES, 16, 0x73, 0, 0),
                    mem(0x100, 0, 0x44, 0, 0),
                    mem(FIELD_ROOT_EVENTS, 32, 0x52, 2, 0),
                    mem(0x100, 0, 0x05, 0, 0xc0ff_a47d),
                    mem(FIELD_GLOBAL_LINES, 48, 0x52, 4, 0),
                ],
            ),
            (
                0x7698_54a1,
                32,
                vec![
                    mem(SLOT_NAME, 0, 0x44, 0, 0),
                    mem(SLOT_FLAG, 16, 0x01, 0, 0),
                    mem(SLOT_PARAM, 20, 0x14, 0, 0),
                    mem(SLOT_EXTRA_HASH, 24, 0x4a, 0, 0),
                ],
            ),
            (
                0x100,
                40,
                vec![mem(MAP_KEY, 0, 0x4a, 0, 0), mem(MAP_ITEM, 8, 0x05, 0, 0x7698_54a1)],
            ),
            (
                0xc80d_a1b3,
                64,
                vec![
                    mem(RULE_IS_LOOKUP, 0, 0x01, 0, 0),
                    mem(RULE_NAME, 8, 0x44, 0, 0),
                    mem(0x100, 0, 0x05, 0, 0xc0ff_a47d),
                    mem(RULE_LINES, 24, 0x52, 2, 0),
                    mem(RULE_LOOKUP_MAP, 40, 0x71, 0, 0),
                ],
            ),
            (
                0x101,
                72,
                vec![mem(MAP_KEY, 0, 0x4a, 0, 0), mem(MAP_ITEM, 8, 0x05, 0, 0xc80d_a1b3)],
            ),
            (
                0xc0ff_a47d,
                32,
                vec![
                    mem(0x100, 0, 0x05, 0, 0x8be3_9ce2),
                    mem(LINE_PARTS, 0, 0x52, 0, 0),
                    mem(0x100, 0, 0x15, 0, 0),
                    mem(LINE_REQUIRED_SLOTS, 16, 0x52, 2, 0),
                ],
            ),
            (
                0x8be3_9ce2,
                24,
                vec![mem(PART_TEXT, 0, 0x44, 0, 0), mem(PART_SLOT_HASH, 16, 0x4a, 0, 0)],
            ),
            (
                0x102,
                8,
                vec![mem(MAP_KEY, 0, 0x4a, 0, 0), mem(MAP_ITEM, 4, 0x15, 0, 0)],
            ),
        ];

        let mut lsch = Vec::new();
        for (h64, sz, mems) in &sdefs {
            lsch.extend_from_slice(&h64.to_le_bytes());
            lsch.extend_from_slice(&0u64.to_le_bytes());
            lsch.extend_from_slice(&[0xaa; 8]);
            lsch.extend_from_slice(&sz.to_le_bytes());
            lsch.extend_from_slice(&0u16.to_le_bytes());
            lsch.extend_from_slice(&(mems.len() as u16).to_le_bytes());
        }
        for (_, _, mems) in &sdefs {
            for m in mems {
                lsch.extend_from_slice(m);
            }
        }

        let mut lrsc = vec![0u8; 80];
        lrsc[..5].copy_from_slice(b"0DRPz");
        lrsc[0x10..0x14].copy_from_slice(&9u32.to_le_bytes()); // root = block 9
        lrsc[0x38..0x3A].copy_from_slice(&(sdefs.len() as u16).to_le_bytes());
        lrsc[0x3C..0x3E].copy_from_slice(&(blocks_raw.len() as u16).to_le_bytes());

        let mut raw = Vec::new();
        for (tag, body) in [(b"PSIN", &psin), (b"LSCH", &lsch), (b"LRSC", &lrsc)] {
            raw.extend_from_slice(tag);
            raw.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
            raw.extend_from_slice(body);
        }

        let parsed = pso::parse(&raw).expect("valid synthetic dispatch PSO");
        let g = decode_pso("synthetic@0", 0, &parsed).expect("decoded dispatch grammar");
        assert_eq!(g.slot_count, 1);
        assert_eq!(g.rule_count, 2);
        assert_eq!(g.event_rule_count, 1);
        assert_eq!(g.lookup_table_count, 1);
        assert_eq!(g.root_events, vec!["event: sample alert"]);
        assert_eq!(g.lookup_entry_count, 2);
        assert_eq!(g.lookup_keys_resolved, 2);

        let ev = &g.rules[0];
        assert!(!ev.is_lookup_table);
        assert_eq!(ev.name, "event: sample alert");
        assert_eq!(ev.lines.len(), 1);
        assert_eq!(ev.lines[0].template, "{unit_kind} status confirmed over radio.");
        assert_eq!(ev.lines[0].required_slots, vec!["unit_kind"]);

        let lt = &g.rules[1];
        assert!(lt.is_lookup_table);
        assert_eq!(lt.name, "unit_kind");
        assert_eq!(lt.lookup_map[0].key_name.as_deref(), Some("alpha"));
        assert_eq!(lt.lookup_map[0].line_index, 0);
        assert_eq!(lt.lookup_map[1].key_name.as_deref(), Some("bravo"));
        assert_eq!(lt.lookup_map[1].line_index, 1);
    }
}
