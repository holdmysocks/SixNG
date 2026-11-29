//! Text output of the `script-code` command.
use anyhow::Result;
use serde_json::json;
use sixng_core::scriptcode::{Instr, Op, Script};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

#[derive(Default)]
pub struct Summary {
    pub functions: usize,
    pub instructions: usize,
    /// Scripts whose code did not decode to the end.
    pub undecoded: usize,
    /// Total switch instructions (`0x9e`) encountered.
    pub switches: usize,
    /// Total switch table entries whose targets were resolved.
    pub switch_targets: usize,
    /// Switch table entries that did not land on an instruction boundary (or had an out-of-bounds table).
    pub bad_switch_targets: usize,
    pub written: usize,
    pub found: usize,
}

fn fmt_mod(s: &Script, module: u8, offset: u32) -> String {
    match s.resolve_call(module, offset) {
        Some((id, o)) if id == s.id => format!("{o:#x}"),
        Some((id, o)) => format!("{id:08x}:{o:#x}"),
        None => format!("module {module}:{offset:#x}"),
    }
}

fn text(s: &Script, i: &Instr) -> String {
    let m = i.mnemonic();
    let o = i.operand();
    let u16_at = |at: usize| u16::from_le_bytes([o[at], o[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes([o[at], o[at + 1], o[at + 2], o[at + 3]]);
    match i.op() {
        Op::Call { module, target } => format!("{m} {}", fmt_mod(s, module, target)),
        Op::Native { rva, args, results } => format!("{m} {rva:#x} args={args} results={results}"),
        Op::Virtual { args, ty, slot } => format!("{m} type={ty:#x} slot={slot} args={args}"),
        Op::Engine { method, ty } => format!("{m} type={ty} method={method}"),
        Op::Const(v) if i.opcode == 0x2f => format!("{m} {} ({v:#x})", f32::from_bits(v)),
        Op::Const(_) if (0x21..=0x2a).contains(&i.opcode) || i.opcode == 0x2c => m.into(),
        Op::Const(v) => format!("{m} {v:#x}"),
        Op::Const64(_) if i.opcode == 0x2b => m.into(),
        Op::Const64(v) => format!("{m} {v:#x}"),
        Op::ConstBit(b) => format!("{m} 1<<{b}"),
        Op::DataRef(off) => format!("{m} data+{off:#x}"),
        Op::Select(a, b) => format!("{m} zero={a:#x} nonzero={b:#x}"),
        Op::Select64(a, b) => format!("{m} zero={a:#x} nonzero={b:#x}"),
        Op::Jump(t) => format!("{m} {t:#x}"),
        Op::Branch { cond, target } => format!("br.{} {target:#x}", cond.as_str()),
        Op::Switch { count, table } => match s.switch_targets(i) {
            Some(targets) => {
                let preview: Vec<String> = targets.iter().take(8).map(|t| format!("{t:#x}")).collect();
                let ellipsis = if targets.len() > 8 { ", ..." } else { "" };
                format!("{m} count={count} table=data+{table:#x} [{}{ellipsis}]", preview.join(", "))
            }
            None => format!("{m} count={count} table=data+{table:#x}"),
        },
        Op::Return(0) | Op::Return(1) => m.into(),
        Op::Return(n) => format!("{m} {n}"),
        Op::Enter { args, locals, align } if align == 0 => format!("{m} args={args} locals={locals}"),
        Op::Enter { args, locals, align } => format!("{m} args={args} locals={locals} align=1<<{align}"),
        Op::LoadStatic { module, offset } | Op::StoreStatic { module, offset } | Op::LoadGlobal { module, offset } | Op::StoreGlobal { module, offset } => {
            format!("{m} {}", fmt_mod(s, module, offset))
        }
        Op::LoadFunc { module, target } => format!("{m} {}", fmt_mod(s, module, target)),
        Op::LoadVirtFunc { ty, slot } => format!("{m} type={ty:#x} slot={slot}"),
        Op::NewObj { ty, args } => format!("{m} type={ty:#x} args={args}"),
        Op::NewArr(ty) => format!("{m} type={ty:#x}"),
        Op::Cast { ty, flags } => format!("{m} type={ty:#x} flags={flags:#x}"),
        Op::Other => match i.opcode {
            0x01 | 0x09 | 0x0b | 0x0c | 0x16 | 0x17 | 0x20 | 0x36 | 0x37 | 0x81 | 0x82 | 0x8f | 0xf9 | 0x103..=0x108 | 0x10a..=0x10f | 0x188 | 0x1d4 | 0x1d6..=0x1d8 | 0x1ea..=0x1ee => {
                format!("{m} {}", o[0])
            }
            0x07 | 0x08 | 0x0a | 0x14 | 0x15 | 0x1f => format!("{m} {} count={}", o[0], o[1]),
            0x38..=0x3f | 0x41..=0x47 | 0x50..=0x57 | 0x59 | 0x63..=0x67 | 0x6b..=0x6f | 0x71..=0x75 | 0x1ef..=0x1f4 => format!("{m} +{:#x}", o[0]),
            0x40 | 0x48 | 0x58 | 0x68 | 0x70 | 0x76 => format!("{m} +{:#x} size={:#x}", o[0], o[1]),
            0x49..=0x4e | 0x1f7 => format!("{m} slots={} +{:#x}", o[0], o[1]),
            0x4f => format!("{m} slots={} +{:#x} size={:#x}", o[0], o[1], o[2]),
            0x69 | 0x6a | 0x77 | 0x78 => format!("{m} +{:#x} count={}", o[0], o[1]),
            0x189 | 0x18b | 0x18c => format!("{m} {}", u16_at(0)),
            0x18a | 0x18d => format!("{m} {} count={}", u16_at(0), u16_at(2)),
            0x193..=0x198 | 0x19a | 0x1a2..=0x1a7 | 0x1a9 | 0x1b2..=0x1b6 | 0x1b8..=0x1bc => format!("{m} +{:#x}", u16_at(0)),
            0x199 | 0x1a8 | 0x1b7 | 0x1bd => format!("{m} +{:#x} size={:#x}", u16_at(0), u16_at(2)),
            0x19b..=0x1a0 => format!("{m} slots={} +{:#x}", u16_at(0), u16_at(2)),
            0x1a1 => format!("{m} slots={} +{:#x} size={:#x}", u16_at(0), u16_at(2), u16_at(4)),
            0x170 => format!("{m} slots={} args={}", o[0], o[1]),
            0x192 => format!("{m} slots={} args={}", u16_at(0), o[2]),
            0xf3 | 0x179 | 0x17a => format!("{m} size={:#x}", u16_at(0)),
            0x1e9 => format!("{m} ({}, {}, {})", f32::from_bits(u32_at(0)), f32::from_bits(u32_at(4)), f32::from_bits(u32_at(8))),
            _ => m.into(),
        },
    }
}

/// Write the index, the disassembly of the scripts `dump` picks and the
/// places where the code uses one of the `find` constants.
pub fn write(scripts: &[(String, Script)], dir: &Path, dump: impl Fn(u32) -> bool, find: &HashSet<u32>) -> Result<Summary> {
    let mut called: HashMap<u32, BTreeSet<u32>> = HashMap::new();
    for (_, s) in scripts {
        for i in s.instructions() {
            if let Op::Call { module, target } = i.op() {
                if let Some((id, t)) = s.resolve_call(module, target).filter(|c| c.0 != s.id) {
                    called.entry(id).or_default().insert(t);
                }
            }
        }
    }
    let mut sum = Summary::default();
    let mut index = sixng_core::atomic::AtomicFile::create(dir.join("index.jsonl"))?;
    let mut hits = if find.is_empty() { None } else { Some(sixng_core::atomic::AtomicFile::create(dir.join("find.jsonl"))?) };
    for (src, s) in scripts {
        let starts = s.function_starts(called.get(&s.id).into_iter().flatten().copied());
        let mut txt = if dump(s.id) { Some(sixng_core::atomic::AtomicFile::create(dir.join(format!("{:08x}.txt", s.id)))?) } else { None };
        let (mut next, mut function, mut count, mut end) = (0, 0, 0usize, 0);
        let mut natives = BTreeSet::new();
        let mut bounds = HashSet::new();
        let mut switch_instrs = Vec::new();
        for i in s.instructions() {
            bounds.insert(i.offset);
            if starts.get(next) == Some(&i.offset) {
                function = i.offset;
                next += 1;
                if let Some(w) = &mut txt {
                    writeln!(w, "\nfunction {function:#x}")?;
                }
            }
            count += 1;
            end = i.offset + 2 + i.operand().len();
            match i.op() {
                Op::Native { rva, .. } => {
                    natives.insert(rva);
                }
                Op::Switch { .. } => {
                    switch_instrs.push(i);
                }
                _ => {}
            }
            if let Some(w) = &mut txt {
                let raw: String = i.operand().iter().map(|b| format!("{b:02x}")).collect();
                let line = format!("  {:06x}  {:03x} {raw:<32} {}", i.offset, i.opcode, text(s, &i));
                writeln!(w, "{}", line.trim_end())?;
            }
            if let Some(w) = &mut hits {
                for c in i.operand().windows(4) {
                    let v = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    if find.contains(&v) {
                        sum.found += 1;
                        let hit = json!({"value": format!("{v:08x}"), "script": format!("{:08x}", s.id),
                            "function": format!("{function:x}"), "offset": format!("{:x}", i.offset), "opcode": format!("{:03x}", i.opcode)});
                        writeln!(w, "{hit}")?;
                    }
                }
            }
        }
        let (mut sw_targets, mut bad_sw) = (0usize, 0usize);
        for sw in &switch_instrs {
            match s.switch_targets(sw) {
                Some(targets) => {
                    sw_targets += targets.len();
                    for t in targets {
                        if usize::try_from(t).is_err_and(|_| true) || !bounds.contains(&(t as usize)) {
                            bad_sw += 1;
                        }
                    }
                }
                None => {
                    bad_sw += 1;
                }
            }
        }
        if let Some(w) = txt {
            w.commit()?;
            sum.written += 1;
        }
        let complete = end == s.code.len();
        sum.functions += starts.len();
        sum.instructions += count;
        sum.undecoded += !complete as usize;
        sum.switches += switch_instrs.len();
        sum.switch_targets += sw_targets;
        sum.bad_switch_targets += bad_sw;
        let natives: Vec<_> = natives.iter().map(|n| format!("{n:x}")).collect();
        let modules: Vec<_> = s.modules.iter().map(|m| format!("{:08x}", m.script)).collect();
        let rec = json!({"id": format!("{:08x}", s.id), "name_hash": format!("{:08x}", s.name_hash), "file": src,
            "code_bytes": s.code.len(), "data_bytes": s.data.len(), "types": s.type_count, "functions": starts.len(),
            "instructions": count, "decoded_to_end": complete, "statics_bytes": s.statics_size, "globals_bytes": s.globals_size,
            "native_table_count": s.native_count, "switches": switch_instrs.len(), "switch_targets": sw_targets,
            "bad_switch_targets": bad_sw, "natives": natives, "modules": modules});
        writeln!(index, "{rec}")?;
    }
    index.commit()?;
    if let Some(w) = hits {
        w.commit()?;
    }
    Ok(sum)
}
