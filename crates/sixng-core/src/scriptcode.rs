//! Compiled script code: resource type 0x59, inside the protected part of
//! `story000_script.rpf` and `script.rpf` (read through `rpf9toc`).
//!
//! The virtual machine is an object-oriented stack machine (types with a
//! parent, interfaces, virtual methods, and garbage-collected references).
//! Layout of the unpacked resource (pointers are `0x5000_0000` + offset):
//!
//! ```text
//! +0x10 u32 script id, +0x18 u16 version (0x6f)
//! +0x24 u32 rotr(x, 12) ^ script id = the RVA of a fixed function in the
//!       game executable the scripts were built for (the loader uses it to
//!       work out the base that native call targets are added to)
//! +0x28/+0x2c u32 type count, +0x30 ptr types (0x88 bytes each)
//! +0x98 ptr array initialisers, {u32 data_offset, u32 byte_size}
//! +0xa8 ptr obfuscated u64 native hash table (+0xb8 entries)
//! +0xb0 ptr obfuscated u32 native RVA table (+0xb8 entries)
//! +0xb8 u32 distinct native call count (matches distinct 0x8b targets)
//! +0xe8 ptr code, +0xf8 u32 code size; +0xf0 ptr data, +0xfc u32 data size
//! +0x114 u32 name hash
//! +0x118 u32 per-thread statics size
//! +0x128/+0x12c u32 size / alignment of the shared module globals buffer
//!       allocated by the loader into +0x158 (accessed by opcodes 0x1c3..=0x1cb, 0x1f8)
//! +0x130 u32 data offset (0xffff_ffff if none)
//! +0x140/+0x144 u32 module count, +0x148 ptr modules, 0x18 bytes each:
//!       {u32 name hash, u32, u32 script id, u32 statics offset,
//!        u32 first type, u32 end type}; module 0 is the script itself
//! ```
//!
//! An instruction is a u16 word, then its operand bytes. Both are stored
//! transformed, so constants in code can't be found by searching for their
//! plain value; the data area is stored plainly. The constants of that
//! transform are read from the game executable ([`Encoding::from_game`]).
//!
//! The opcode numbers are the game's own handler indices (0..530). Every
//! opcode's operand length and mnemonic are derived from the interpreter's
//! handler table; see [`Instr::mnemonic`] and [`Op`]. Branch and switch
//! targets count from the first operand byte (`offset + 2`).
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;
use std::path::Path;

/// Resource type of a compiled script.
pub const RESOURCE_TYPE: u32 = 0x59;
const VERSION: u16 = 0x6f;
const BASE: u64 = 0x5000_0000;

// Where the interpreter of the supported build decodes an instruction: RVAs
// of machine instructions, each with its first bytes. The four bytes after
// those are the value itself (word multiplier) or the relative address it is
// loaded from. A constant with two sites must be the same at both.
type Site = (usize, &'static [u8]);
const VPXOR: &[u8] = &[0xc5, 0xf9, 0xef, 0x05];
const WORD_MUL_AT: [Site; 2] = [(0x3de_2601, &[0x69, 0xc7]), (0x3de_2671, &[0x69, 0xc0])];
const BYTE_MUL_AT: [Site; 1] = [(0x3de_257d, &[0xc4, 0xe2, 0x79, 0x79, 0x35])];
const XOR_LOW_AT: [Site; 2] = [(0x3de_25a0, VPXOR), (0x3de_264b, VPXOR)];
const XOR_HIGH_AT: [Site; 2] = [(0x3de_4354, VPXOR), (0x3de_6676, VPXOR)];

/// The constants that instructions are stored with. They are read from the
/// game executable and are not part of SixNG.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Encoding {
    /// The opcode is the stored word times this.
    pub word_mul: u16,
    /// An operand byte is the stored byte, XORed with the byte of `byte_xor`
    /// at its position, times this.
    pub byte_mul: u8,
    pub byte_xor: [u8; 16],
}

/// Reads a number of bytes at an RVA.
type ReadAt<'a> = dyn FnMut(usize, usize) -> Result<Vec<u8>> + 'a;

impl Encoding {
    /// Read the constants from the executable in the game folder, which is
    /// only read as a file. Fails if it is missing, another build or not as
    /// expected.
    pub fn from_game(game: &Path) -> Result<Encoding> {
        let mut exe = crate::gameexe::GameExe::open(game).context("the script code needs the game executable")?;
        Self::read_with(&mut |rva, len| exe.read(rva, len)).context("can't read how script code is stored from the game executable")
    }

    fn read_with(read: &mut ReadAt) -> Result<Encoding> {
        let word = same(&WORD_MUL_AT, |site| Ok(u32::from_le_bytes(field(read, site)?)))?;
        ensure!(word <= u16::MAX as u32 && word % 2 == 1, "unexpected word multiplier");
        let byte = same(&BYTE_MUL_AT, |site| loaded(read, site, 2))?;
        ensure!(byte[0] % 2 == 1 && byte[1] == 0, "unexpected byte multiplier");
        let mut byte_xor = [0; 16];
        for (half, sites) in byte_xor.chunks_exact_mut(8).zip([XOR_LOW_AT, XOR_HIGH_AT]) {
            let v = same(&sites, |site| loaded(read, site, 16))?;
            ensure!(v[..8].iter().any(|&b| b != 0) && v[8..].iter().all(|&b| b == 0), "unexpected operand XOR bytes");
            half.copy_from_slice(&v[..8]);
        }
        Ok(Encoding { word_mul: word as u16, byte_mul: byte[0], byte_xor })
    }
}

/// Extract the 64-bit native hash embedded in a native wrapper's query branch
/// (`cmp dword ptr [rcx+0x10], 0; ... js <stub>` -> `movabs r64, imm64`).
/// Read dynamically from the user's game executable; returns `None` if the
/// wrapper does not follow the standard stub pattern.
pub fn native_hash_from_bytes(stub: &[u8]) -> Option<u64> {
    // Standard native wrappers check `cmp dword ptr [rcx+0x10], 0` (83 79 10 00)
    // and jump on sign (`78 rel8` or `0f 88 rel32`) to a tiny block containing
    // `movabs r64, imm64` (48 b8..bf <imm64>).
    let cmp_pos = stub.windows(4).position(|w| w == [0x83, 0x79, 0x10, 0x00])?;
    let after = stub.get(cmp_pos + 4..)?;
    let rel_target = after.windows(2).enumerate().find_map(|(i, w)| {
        if w[0] == 0x78 && i < 16 {
            let disp = w[1] as i8 as isize;
            (cmp_pos + 4 + i + 2).checked_add_signed(disp)
        } else if w == [0x0f, 0x88] && i < 16 {
            let b = after.get(i + 2..i + 6)?;
            let disp = i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as isize;
            (cmp_pos + 4 + i + 6).checked_add_signed(disp)
        } else {
            None
        }
    })?;
    let tail = stub.get(rel_target..rel_target.saturating_add(24).min(stub.len()))?;
    for w in tail.windows(10) {
        if w[0] == 0x48 && (0xb8..=0xbf).contains(&w[1]) {
            return Some(u64::from_le_bytes([w[2], w[3], w[4], w[5], w[6], w[7], w[8], w[9]]));
        }
    }
    None
}

/// Read the 64-bit native hash for `rva` from an opened [`crate::gameexe::GameExe`].
pub fn native_hash(exe: &mut crate::gameexe::GameExe, rva: u32) -> Option<u64> {
    let stub = exe.read(rva as usize, 0xc0).ok()?;
    native_hash_from_bytes(&stub)
}

/// The value that all sites agree on.
fn same<T: PartialEq>(sites: &[Site], mut get: impl FnMut(Site) -> Result<T>) -> Result<T> {
    let mut value = None;
    for &site in sites {
        let v = get(site)?;
        if let Some(first) = &value {
            ensure!(*first == v, "the instruction at {:#x} uses a different value than expected", site.0);
        }
        value = Some(v);
    }
    value.context("no instruction to read")
}

/// The four bytes after the fixed start of the instruction at a site.
fn field(read: &mut ReadAt, (at, start): Site) -> Result<[u8; 4]> {
    let b = read(at, start.len() + 4)?;
    match b.strip_prefix(start).and_then(|v| v.try_into().ok()) {
        Some(v) => Ok(v),
        None => bail!("not the expected instruction at {at:#x}"),
    }
}

/// `len` bytes from the address that the instruction at a site loads from.
fn loaded(read: &mut ReadAt, site: Site, len: usize) -> Result<Vec<u8>> {
    // The address is relative to the end of the instruction.
    let end = site.0 + site.1.len() + 4;
    let offset = i32::from_le_bytes(field(read, site)?);
    let rva = end.checked_add_signed(offset as isize).context("an address is outside the executable")?;
    let b = read(rva, len)?;
    ensure!(b.len() == len, "short read at {rva:#x}");
    Ok(b)
}

/// Operand bytes after each opcode word.
#[rustfmt::skip]
static OPERAND_LEN: [u8; 530] = [
    0, 1, 0, 0, 0, 0, 0, 2, 2, 1, 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 2, 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 2,
    1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 4, 4, 8, 4, 16, 1, 4, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    2, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 3, 1, 1, 1, 1, 1, 1, 1, 1, 2, 1, 2, 2, 2, 2, 2, 2,
    3, 2, 1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 2, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 3, 5, 5,
    0, 1, 1, 1, 2, 5, 3, 6, 4, 3, 2, 6, 4, 5, 2, 1, 0, 0, 1, 1, 0, 1, 4, 5, 0, 4, 0, 0, 4, 1, 8, 4,
    1, 4, 4, 1, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 4, 4, 4, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 8, 16, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 1, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 2, 1, 4, 0, 2, 5, 4, 1, 2, 2, 4, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 4, 2, 2, 4, 4, 7, 6, 2, 3, 2, 2, 2, 2, 2, 2, 4, 2, 4, 4, 4, 4, 4,
    4, 6, 2, 2, 2, 2, 2, 2, 4, 2, 5, 5, 5, 5, 5, 5, 7, 5, 2, 2, 2, 2, 2, 4, 2, 2, 2, 2, 2, 4, 5, 5,
    5, 5, 7, 5, 5, 5, 5, 5, 5, 7, 5, 7, 0, 4, 4, 4, 4, 2, 2, 0, 1, 0, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 12, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 5, 5, 2, 5, 16, 0, 5, 5, 6, 6, 2,
    2, 2, 2, 0, 4, 6, 5, 5, 4, 0, 4, 4, 0, 0, 0, 4, 4, 5,
];

/// Mnemonic for every opcode (0..530), derived from the VM handler table.
#[rustfmt::skip]
static OPCODE_NAMES: [&str; 530] = [
    // 0x000..=0x00b: nop & arguments ([frame+0x10])
    "nop", "ldarg.s", "ldarg.0", "ldarg.1", "ldarg.2", "ldarg.3", "ldarg.4", "ldarg.n",
    "ldarg.vec", "starg.s", "starg.n", "ldarga.s",
    // 0x00c..=0x020: locals ([frame+0x18])
    "ldloc.s", "ldloc.0", "ldloc.1", "ldloc.2", "ldloc.3", "ldloc.4", "ldloc.5", "ldloc.6",
    "ldloc.n", "ldloc.vec", "ldloca.s", "stloc.s", "stloc.0", "stloc.1", "stloc.2", "stloc.3",
    "stloc.4", "stloc.5", "stloc.6", "stloc.n", "stloc.peek",
    // 0x021..=0x034: constants & data literal
    "const.0", "const.1", "const.2", "const.3", "const.4", "const.5", "const.6", "const.7",
    "const.8", "const.9", "const.-1", "const.1f", "const.u8", "const.u32", "const.f32", "const.u64",
    "const.u8x4", "const.u32x4", "const.bit", "lddata",
    // 0x035..=0x037: stack dup/pick
    "dup", "dup.n", "pick",
    // 0x038..=0x041: object field loads (obj + 8 + u8)
    "ldfld.i8", "ldfld.u8", "ldfld.i16", "ldfld.u16", "ldfld.u32", "ldfld.this.u32", "ldfld.u64", "ldfld.this.u64",
    "ldfld.blk", "ldflda",
    // 0x042..=0x048: extended object field loads (obj + 0x18 + u8)
    "ldfldx.i8", "ldfldx.u8", "ldfldx.i16", "ldfldx.u16", "ldfldx.u32", "ldfldx.u64", "ldfldx.blk",
    // 0x049..=0x04f: stack value-type field extract
    "ldval.i8", "ldval.u8", "ldval.i16", "ldval.u16", "ldval.u32", "ldval.u64", "ldval.blk",
    // 0x050..=0x059: raw pointer/struct field loads (ptr + u8)
    "ldptr.i8", "ldptr.u8", "ldptr.i16", "ldptr.u16", "ldptr.u32", "ldptr.this.u32", "ldptr.u64", "ldptr.this.u64",
    "ldptr.blk", "addptr.u8",
    // 0x05a..=0x061: per-thread static field loads (u8 mod, u8 off)
    "ldsfld.i8", "ldsfld.u8", "ldsfld.i16", "ldsfld.u16", "ldsfld.u32", "ldsfld.u64", "ldsfld.blk", "ldsflda",
    // 0x062: engine global load
    "ldeng",
    // 0x063..=0x06a: object field stores (obj + 8 + u8)
    "stfld.u8", "stfld.u16", "stfld.u32", "stfld.u64", "stfld.ref", "stfld.blk", "stfld.u32n", "stfld.u64n",
    // 0x06b..=0x070: extended object field stores (obj + 0x18 + u8)
    "stfldx.u8", "stfldx.u16", "stfldx.u32", "stfldx.u64", "stfldx.ref", "stfldx.blk",
    // 0x071..=0x078: raw pointer/struct field stores (ptr + u8)
    "stptr.u8", "stptr.u16", "stptr.u32", "stptr.u64", "stptr.ref", "stptr.blk", "stptr.u32n", "stptr.u64n",
    // 0x079..=0x07d: per-thread static field stores (u8 mod, u8 off)
    "stsfld.u8", "stsfld.u16", "stsfld.u32", "stsfld.u64", "stsfld.blk",
    // 0x07e..=0x07f: delegates
    "ldftn", "ldvirtftn",
    // 0x080..=0x082: stack pop/rot
    "pop", "pop.n", "rot.n",
    // 0x083..=0x09b: frames, calls, casts, returns, alloc/box/array
    "enter", "enter.align", "call", "call.s", "callvirt", "callvirt.s", "callvirt.bi", "calleng",
    "native", "calli", "castclass", "castclass.bi", "unbox.at", "ret", "ret.1", "ret.n",
    "newarr.bi", "stelem.ref", "box.bi", "box", "newobj", "typeof.str", "typeof", "ldelem.u64",
    "ldelema",
    // 0x09c..=0x0c4: jumps, switch, conditional branches
    "jmp", "jmp.s", "switch", "br.z32", "br.z32.s", "br.z64", "br.nz32", "br.nz32.s",
    "br.nz64", "br.eq32", "br.eq64", "br.eq.f32", "br.ne.f64", "br.ne32", "br.ne64", "br.ne.f32",
    "br.ne.f64", "br.gt.i32", "br.gt.u32", "br.gt.i64", "br.gt.u64", "br.gt.f32", "br.gt.f64", "br.ge.i32",
    "br.ge.u32", "br.ge.i64", "br.ge.u64", "br.ge.f32", "br.ge.f64", "br.lt.i32", "br.lt.u32", "br.lt.i64",
    "br.lt.u64", "br.lt.f32", "br.lt.f64", "br.le.i32", "br.le.u32", "br.le.i64", "br.le.u64", "br.le.f32",
    "br.le.f64",
    // 0x0c5..=0x0e8: comparisons
    "cz.32", "cz.64", "cnz.32", "cnz.64", "ceq.32", "ceq.64", "ceq.f32", "ceq.f64",
    "cgt.i32", "cgt.u32", "cgt.i64", "cgt.u64", "cgt.f32", "cgt.f64", "clt.i32", "clt.u32",
    "clt.i64", "clt.u64", "clt.f32", "clt.f64", "cne.32", "cne.64", "cne.f32", "cne.f64",
    "cge.i32", "cge.u32", "cge.i64", "cge.u64", "cge.f32", "cge.f64", "cle.i32", "cle.u32",
    "cle.i64", "cle.u64", "cle.f32", "cle.f64",
    // 0x0e9..=0x0ec: select / ternary
    "select.stk", "select.u8", "select.u32", "select.u64",
    // 0x0ed..=0x0f9: indirect memory loads/stores
    "ldind.i8", "ldind.u8", "ldind.i16", "ldind.u16", "ldind.u32", "ldind.u64", "ldind.blk", "stind.u8",
    "stind.u16", "stind.u32", "stind.u64", "stind.ref", "ldind.at",
    // 0x0fa..=0x11f: arithmetic
    "add.i32", "add.i64", "add.f32", "add.f64", "sub.i32", "sub.i64", "sub.f32", "sub.f64",
    "inc.i32", "inc.arg", "inc.loc", "inc.fld", "inc.ptr", "postinc.arg", "postinc.loc", "dec.i32",
    "dec.arg", "dec.loc", "dec.fld", "dec.ptr", "postdec.arg", "postdec.loc", "mul.i32", "mul.i64",
    "mul.f32", "mul.f64", "div.i32", "div.u32", "div.i64", "div.u64", "div.f32", "div.f64",
    "rem.i32", "rem.u32", "rem.i64", "rem.u64", "rem.f32", "rem.f64",
    // 0x120..=0x12d: bitwise & shifts
    "and.32", "and.64", "or.32", "or.64", "xor.32", "xor.64", "not.32", "not.64",
    "shl.32", "shl.64", "sar.32", "shr.32", "sar.64", "shr.64",
    // 0x12e..=0x154: unary & scalar math
    "neg.i32", "neg.i64", "neg.f32", "neg.f64", "abs.i32", "abs.i64", "abs.f32", "sqrt.f32",
    "sqr.f32", "pow.i32", "pow.i64", "pow.f32", "sin.f32", "asin.f32", "cos.f32", "acos.f32",
    "tan.f32", "atan.f32", "atan2.f32", "max.i32", "max.u32", "max.i64", "max.u64", "max.f32",
    "min.i32", "min.u32", "min.i64", "min.u64", "min.f32", "round.f32", "floor.f32", "ceil.f32",
    "clamp.i32", "clamp.u32", "clamp.f32", "lerp.f32", "sign.i32", "sign.i64", "sign.f32",
    // 0x155..=0x16e: scalar conversions
    "conv.i8", "conv.i8.64", "conv.u8", "conv.u8.64", "conv.i16", "conv.i16.64", "conv.u16", "conv.u16.64",
    "conv.i32.nop", "conv.f32.i32", "conv.f64.i32", "conv.u32.nop", "conv.i32.i64", "conv.f32.i64", "conv.f64.i64", "conv.u32.u64",
    "conv.i32.f32", "conv.u32.f32", "conv.i64.f32", "conv.u64.f32", "conv.f64.f32", "conv.i32.f64", "conv.u32.f64", "conv.i64.f64",
    "conv.u64.f64", "conv.f32.f64",
    // 0x16f..=0x188: objects, boxing, blocks, arrays
    "newobj.eng", "initobj.stk", "newval.eng", "unbox.bi", "unbox", "unbox.ptr", "box.ptr.bi", "box.ptr",
    "stobj", "stobj.bi", "initblk", "memeq", "newarr", "initarr", "ldlen", "ldelem.i8",
    "ldelem.u8", "ldelem.i16", "ldelem.u16", "ldelem.u32", "ldelem.blk", "stelem.u8", "stelem.u16", "stelem.u32",
    "stelem.u64", "stelem.blk",
    // 0x189..=0x1c2: wide (u16/u32) locals, calls, fields, statics
    "ldloc.w", "ldloc.n.w", "ldloca.w", "stloc.w", "stloc.n.w", "enter.w", "callvirt.w", "ldvirtftn.w",
    "ldftn.eng", "initobj.stk.w", "ldfld.i8.w", "ldfld.u8.w", "ldfld.i16.w", "ldfld.u16.w", "ldfld.u32.w", "ldfld.u64.w",
    "ldfld.blk.w", "ldflda.w", "ldval.i8.w", "ldval.u8.w", "ldval.i16.w", "ldval.u16.w", "ldval.u32.w", "ldval.u64.w",
    "ldval.blk.w", "ldptr.i8.w", "ldptr.u8.w", "ldptr.i16.w", "ldptr.u16.w", "ldptr.u32.w", "ldptr.u64.w", "ldptr.blk.w",
    "addptr.u16", "ldsfld.i8.w", "ldsfld.u8.w", "ldsfld.i16.w", "ldsfld.u16.w", "ldsfld.u32.w", "ldsfld.u64.w", "ldsfld.blk.w",
    "ldsflda.w", "stfld.u8.w", "stfld.u16.w", "stfld.u32.w", "stfld.u64.w", "stfld.ref.w", "stfld.blk.w", "stptr.u8.w",
    "stptr.u16.w", "stptr.u32.w", "stptr.u64.w", "stptr.ref.w", "stptr.blk.w", "stsfld.u8.w", "stsfld.u16.w", "stsfld.u32.w",
    "stsfld.u64.w", "stsfld.blk.w",
    // 0x1c3..=0x1cb: shared module globals (+0x158 buffer, sized by +0x128)
    "ldgfld.i8", "ldgfld.u8", "ldgfld.i16", "ldgfld.u16", "ldgfld.u32", "ldgfld.u64", "ldgfld.blk", "ldgflda",
    "stgfld.blk",
    // 0x1cc..=0x1d8: ldlen64, replication/dirty-tracking hooks, stack alloc/indexing
    "ldlen.64", "rep.fld", "rep.ptr", "rep.fld.mark", "rep.ptr.mark", "rep.fld.ref", "rep.ptr.ref", "rep.elem",
    "rep.elem.n", "rep.elem.ref", "localloc.align", "ldidxa", "ldstka",
    // 0x1d9..=0x1f8: SIMD vec3/vec4 math & load/store
    "vec.add", "vec.sub", "vec.mul", "vec.div", "vec.min", "vec.max", "vec.clamp", "vec.lerp",
    "vec.scale", "vec.madd", "vec4.dot", "vec4.norm", "vec.splat", "vec3.dot", "vec3.norm", "vec3.make",
    "const.vec3", "ldarg.v4", "starg.v4", "ldloc.v4", "stloc.v4", "stloc.peek.v4", "ldfld.v4", "stfld.v4",
    "ldfldx.v4", "stfldx.v4", "ldptr.v4", "stptr.v4", "ldsfld.v4", "stsfld.v4", "ldval.v4", "ldgfld.v4",
    // 0x1f9..=0x211: runtime hotpatch & stripped debug/profiler stubs
    "hotpatch", "dbg.zero2", "dbg.nop.5a", "dbg.nop.5b", "dbg.nop.6a", "dbg.nop.6b", "dbg.nop.2a", "dbg.nop.2b",
    "dbg.nop.2c", "dbg.nop.2d", "dbg.nop.0a", "dbg.nop.4a", "dbg.nop.6c", "dbg.nop.5c", "dbg.nop.5d", "dbg.nop.4b",
    "dbg.nop.0b", "dbg.nop.4c", "dbg.pop.4", "dbg.pop.0", "dbg.nop.0c", "dbg.nop.0d", "dbg.nop.4d", "dbg.push0.4",
    "dbg.nop.5e",
];

/// A script that this one can call into. Module 0 is the script itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Module {
    pub name_hash: u32,
    pub script: u32,
}

/// Condition checked by a conditional branch instruction (`0x9f..=0xc4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchCond {
    Zero32,
    Zero64,
    NonZero32,
    NonZero64,
    Eq32,
    Eq64,
    EqF32,
    Ne32,
    Ne64,
    NeF32,
    /// Note: opcodes `0xa8` and `0xac` share the same handler in the supported
    /// build, which branches when the two f64 values are unequal or unordered.
    NeF64,
    GtI32,
    GtU32,
    GtI64,
    GtU64,
    GtF32,
    GtF64,
    GeI32,
    GeU32,
    GeI64,
    GeU64,
    GeF32,
    GeF64,
    LtI32,
    LtU32,
    LtI64,
    LtU64,
    LtF32,
    LtF64,
    LeI32,
    LeU32,
    LeI64,
    LeU64,
    LeF32,
    LeF64,
}

impl BranchCond {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zero32 => "z32",
            Self::Zero64 => "z64",
            Self::NonZero32 => "nz32",
            Self::NonZero64 => "nz64",
            Self::Eq32 => "eq32",
            Self::Eq64 => "eq64",
            Self::EqF32 => "eq.f32",
            Self::Ne32 => "ne32",
            Self::Ne64 => "ne64",
            Self::NeF32 => "ne.f32",
            Self::NeF64 => "ne.f64",
            Self::GtI32 => "gt.i32",
            Self::GtU32 => "gt.u32",
            Self::GtI64 => "gt.i64",
            Self::GtU64 => "gt.u64",
            Self::GtF32 => "gt.f32",
            Self::GtF64 => "gt.f64",
            Self::GeI32 => "ge.i32",
            Self::GeU32 => "ge.u32",
            Self::GeI64 => "ge.i64",
            Self::GeU64 => "ge.u64",
            Self::GeF32 => "ge.f32",
            Self::GeF64 => "ge.f64",
            Self::LtI32 => "lt.i32",
            Self::LtU32 => "lt.u32",
            Self::LtI64 => "lt.i64",
            Self::LtU64 => "lt.u64",
            Self::LtF32 => "lt.f32",
            Self::LtF64 => "lt.f64",
            Self::LeI32 => "le.i32",
            Self::LeU32 => "le.u32",
            Self::LeI64 => "le.i64",
            Self::LeU64 => "le.u64",
            Self::LeF32 => "le.f32",
            Self::LeF64 => "le.f64",
        }
    }
}

/// Decoded structured view of an instruction. Every opcode also has a name via
/// [`Instr::mnemonic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Call into a module at a code offset.
    Call { module: u8, target: u32 },
    /// Call of a function in the game executable, by RVA (valid only for the
    /// build the scripts shipped with).
    Native { rva: u32, args: u8, results: u8 },
    /// Virtual or interface method call. Types with bit 31 set are built in.
    Virtual { args: u8, ty: u32, slot: u16 },
    /// Call of a method of a built-in type.
    Engine { method: u8, ty: u8 },
    /// Push a 32-bit constant (small int `0..=9`, `1.0f` bits, `u8`, `u32`, `f32` bits).
    Const(u32),
    /// Push a 64-bit constant (`-1` or `u64`).
    Const64(u64),
    /// Push `1u64 << bit`.
    ConstBit(u8),
    /// Push a pointer to an object/string literal stored at `data + offset` (`0x34`).
    DataRef(u32),
    /// Replace the top value with the first constant if it is 0, else with
    /// the second (`0xea`, `0xeb`).
    Select(u32, u32),
    /// 64-bit constant select (`0xec`).
    Select64(u64, u64),
    /// Unconditional jump (`0x9c`, `0x9d`).
    Jump(i64),
    /// Conditional branch (`0x9f..=0xc4`).
    Branch { cond: BranchCond, target: i64 },
    /// Jump through a table of `count` signed i32 offsets at `data + table` (`0x9e`).
    /// Each case `i < count` jumps to `instr.offset + 2 + table[i]`; out-of-range falls through.
    Switch { count: u32, table: u32 },
    /// Return from function (`0x90` = 0 values, `0x91` = 1 value, `0x92` = N values).
    Return(u8),
    /// Function prologue (`0x83`, `0x84`, `0x18e`).
    Enter { args: u8, locals: u16, align: u8 },
    /// Load from per-thread module statics (`0x5a..=0x61`, `0x1aa..=0x1b1`, `0x1f5`).
    LoadStatic { module: u8, offset: u32 },
    /// Store to per-thread module statics (`0x79..=0x7d`, `0x1be..=0x1c2`, `0x1f6`).
    StoreStatic { module: u8, offset: u32 },
    /// Load from shared module globals (`+0x158` buffer; `0x1c3..=0x1ca`, `0x1f8`).
    LoadGlobal { module: u8, offset: u32 },
    /// Store to shared module globals (`+0x158` buffer; `0x1cb`).
    StoreGlobal { module: u8, offset: u32 },
    /// Load function pointer / delegate (`0x7e`).
    LoadFunc { module: u8, target: u32 },
    /// Load virtual method pointer (`0x7f`, `0x190`).
    LoadVirtFunc { ty: u32, slot: u16 },
    /// Allocate script object (`0x97`).
    NewObj { ty: u32, args: u8 },
    /// Allocate array (`0x93` built-in with bit 31 set, `0x17b` script type).
    NewArr(u32),
    /// Cast / type-check (`0x8d`, `0x8e` built-in with bit 31 set).
    Cast { ty: u32, flags: u8 },
    /// Any other VM instruction (use [`Instr::mnemonic`] for its exact operation).
    Other,
}

/// One decoded instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instr {
    /// Offset of the opcode word in the code.
    pub offset: usize,
    pub opcode: u16,
    operand: [u8; 16],
    len: u8,
}

impl Instr {
    /// The operand bytes, decoded.
    pub fn operand(&self) -> &[u8] {
        &self.operand[..self.len as usize]
    }

    /// Short VM mnemonic for this opcode (all 530 opcodes are named).
    pub fn mnemonic(&self) -> &'static str {
        OPCODE_NAMES.get(self.opcode as usize).copied().unwrap_or("unknown")
    }

    pub fn op(&self) -> Op {
        let o = &self.operand;
        let u16_at = |i: usize| u16::from_le_bytes([o[i], o[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([o[i], o[i + 1], o[i + 2], o[i + 3]]);
        let u64_at = |i: usize| u64::from_le_bytes([o[i], o[i + 1], o[i + 2], o[i + 3], o[i + 4], o[i + 5], o[i + 6], o[i + 7]]);
        let near = self.offset as i64 + 2 + (o[0] as i8) as i64;
        let far = self.offset as i64 + 2 + (u32_at(0) as i32) as i64;
        match self.opcode {
            0x21..=0x2a => Op::Const((self.opcode - 0x21) as u32),
            0x2b => Op::Const64(u64::MAX),
            0x2c => Op::Const(0x3f80_0000),
            0x2d => Op::Const(o[0] as u32),
            0x2e | 0x2f => Op::Const(u32_at(0)),
            0x30 => Op::Const64(u64_at(0)),
            0x33 => Op::ConstBit(o[0]),
            0x34 => Op::DataRef(u32_at(0)),
            0x5a..=0x61 => Op::LoadStatic { module: o[0], offset: o[1] as u32 },
            0x79..=0x7d => Op::StoreStatic { module: o[0], offset: o[1] as u32 },
            0x7e => Op::LoadFunc { module: o[0], target: u32_at(1) },
            0x7f => Op::LoadVirtFunc { ty: u32_at(0), slot: o[4] as u16 },
            0x83 => Op::Enter { args: o[0] >> 4, locals: (o[0] & 0xf) as u16, align: 0 },
            0x84 => Op::Enter { args: o[0] >> 4, locals: (o[0] & 0xf) as u16, align: o[1] },
            0x18e => Op::Enter { args: o[0], locals: u16_at(1), align: o[3] },
            0x85 => Op::Call { module: o[0], target: u32_at(1) },
            0x86 => Op::Call { module: o[0], target: u16_at(1) as u32 },
            0x87 => Op::Virtual { args: o[0], ty: u32_at(1), slot: o[5] as u16 },
            0x88 => Op::Virtual { args: o[0], ty: u16_at(1) as u32, slot: o[3] as u16 },
            0x89 => Op::Virtual { args: o[0], ty: o[1] as u32 | 0x8000_0000, slot: o[2] as u16 },
            0x18f => Op::Virtual { args: o[0], ty: u32_at(1), slot: u16_at(5) },
            0x190 => Op::LoadVirtFunc { ty: u32_at(0), slot: u16_at(4) },
            0x8a => Op::Engine { method: o[0], ty: o[1] },
            0x8b => Op::Native { rva: u32_at(0), args: o[4], results: o[5] },
            0x8d => Op::Cast { ty: u32_at(0), flags: o[4] },
            0x8e => Op::Cast { ty: o[0] as u32 | 0x8000_0000, flags: o[1] },
            0x90 => Op::Return(0),
            0x91 => Op::Return(1),
            0x92 => Op::Return(o[0]),
            0x93 => Op::NewArr(o[0] as u32 | 0x8000_0000),
            0x97 => Op::NewObj { ty: u32_at(0), args: o[4] },
            0x9c => Op::Jump(far),
            0x9d => Op::Jump(near),
            0x9e => Op::Switch { count: u32_at(0), table: u32_at(4) },
            0x9f => Op::Branch { cond: BranchCond::Zero32, target: far },
            0xa0 => Op::Branch { cond: BranchCond::Zero32, target: near },
            0xa1 => Op::Branch { cond: BranchCond::Zero64, target: far },
            0xa2 => Op::Branch { cond: BranchCond::NonZero32, target: far },
            0xa3 => Op::Branch { cond: BranchCond::NonZero32, target: near },
            0xa4 => Op::Branch { cond: BranchCond::NonZero64, target: far },
            0xa5 => Op::Branch { cond: BranchCond::Eq32, target: far },
            0xa6 => Op::Branch { cond: BranchCond::Eq64, target: far },
            0xa7 => Op::Branch { cond: BranchCond::EqF32, target: far },
            0xa8 => Op::Branch { cond: BranchCond::NeF64, target: far },
            0xa9 => Op::Branch { cond: BranchCond::Ne32, target: far },
            0xaa => Op::Branch { cond: BranchCond::Ne64, target: far },
            0xab => Op::Branch { cond: BranchCond::NeF32, target: far },
            0xac => Op::Branch { cond: BranchCond::NeF64, target: far },
            0xad => Op::Branch { cond: BranchCond::GtI32, target: far },
            0xae => Op::Branch { cond: BranchCond::GtU32, target: far },
            0xaf => Op::Branch { cond: BranchCond::GtI64, target: far },
            0xb0 => Op::Branch { cond: BranchCond::GtU64, target: far },
            0xb1 => Op::Branch { cond: BranchCond::GtF32, target: far },
            0xb2 => Op::Branch { cond: BranchCond::GtF64, target: far },
            0xb3 => Op::Branch { cond: BranchCond::GeI32, target: far },
            0xb4 => Op::Branch { cond: BranchCond::GeU32, target: far },
            0xb5 => Op::Branch { cond: BranchCond::GeI64, target: far },
            0xb6 => Op::Branch { cond: BranchCond::GeU64, target: far },
            0xb7 => Op::Branch { cond: BranchCond::GeF32, target: far },
            0xb8 => Op::Branch { cond: BranchCond::GeF64, target: far },
            0xb9 => Op::Branch { cond: BranchCond::LtI32, target: far },
            0xba => Op::Branch { cond: BranchCond::LtU32, target: far },
            0xbb => Op::Branch { cond: BranchCond::LtI64, target: far },
            0xbc => Op::Branch { cond: BranchCond::LtU64, target: far },
            0xbd => Op::Branch { cond: BranchCond::LtF32, target: far },
            0xbe => Op::Branch { cond: BranchCond::LtF64, target: far },
            0xbf => Op::Branch { cond: BranchCond::LeI32, target: far },
            0xc0 => Op::Branch { cond: BranchCond::LeU32, target: far },
            0xc1 => Op::Branch { cond: BranchCond::LeI64, target: far },
            0xc2 => Op::Branch { cond: BranchCond::LeU64, target: far },
            0xc3 => Op::Branch { cond: BranchCond::LeF32, target: far },
            0xc4 => Op::Branch { cond: BranchCond::LeF64, target: far },
            0xea => Op::Select(o[0] as u32, o[1] as u32),
            0xeb => Op::Select(u32_at(0), u32_at(4)),
            0xec => Op::Select64(u64_at(0), u64_at(8)),
            0x17b => Op::NewArr(u32_at(0)),
            0x1aa..=0x1b1 | 0x1f5 => Op::LoadStatic { module: o[0], offset: u32_at(1) },
            0x1be..=0x1c2 | 0x1f6 => Op::StoreStatic { module: o[0], offset: u32_at(1) },
            0x1c3..=0x1ca | 0x1f8 => Op::LoadGlobal { module: o[0], offset: u32_at(1) },
            0x1cb => Op::StoreGlobal { module: o[0], offset: u32_at(1) },
            _ => Op::Other,
        }
    }
}

/// Decode the instruction at `offset`; `None` at the end of the code, for an
/// opcode the machine doesn't have, or for one cut off by the end.
pub fn decode(enc: &Encoding, code: &[u8], offset: usize) -> Option<Instr> {
    let start = offset.checked_add(2)?;
    let w = code.get(offset..start)?;
    let opcode = u16::from_le_bytes([w[0], w[1]]).wrapping_mul(enc.word_mul);
    let len = *OPERAND_LEN.get(opcode as usize)?;
    let raw = code.get(start..start.checked_add(len as usize)?)?;
    let mut operand = [0u8; 16];
    for (d, (b, k)) in operand.iter_mut().zip(raw.iter().zip(enc.byte_xor)) {
        *d = (b ^ k).wrapping_mul(enc.byte_mul);
    }
    Some(Instr { offset, opcode, operand, len })
}

/// A parsed script.
pub struct Script {
    pub id: u32,
    pub name_hash: u32,
    pub type_count: u32,
    /// Distinct native call count stored at header `+0xb8`.
    pub native_count: u32,
    /// Per-thread statics size stored at header `+0x118`.
    pub statics_size: u32,
    /// Shared module globals buffer size (`+0x128`, allocated at runtime into `+0x158`).
    pub globals_size: u32,
    /// Shared module globals buffer alignment (`+0x12c`).
    pub globals_align: u32,
    /// Optional data offset from header `+0x130` (`None` when `0xffff_ffff`).
    pub source_offset: Option<u32>,
    pub modules: Vec<Module>,
    pub code: Vec<u8>,
    pub data: Vec<u8>,
    encoding: Encoding,
}

fn u32_at(d: &[u8], o: usize) -> Result<u32> {
    match d.get(o..o + 4) {
        Some(b) => Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        None => bail!("script: offset {o:#x} is outside the file"),
    }
}

/// The bytes a header pointer names (empty if `size` is 0).
fn area(d: &[u8], ptr_at: usize, size: usize) -> Result<&[u8]> {
    if size == 0 {
        return Ok(&[]);
    }
    let p = u32_at(d, ptr_at)? as u64 | (u32_at(d, ptr_at + 4)? as u64) << 32;
    let start = p.checked_sub(BASE).and_then(|s| usize::try_from(s).ok());
    let r = start.and_then(|s| d.get(s..s.checked_add(size)?));
    r.ok_or_else(|| anyhow::anyhow!("script: pointer {p:#x} (size {size:#x}) is outside the file"))
}

impl Script {
    /// Parse an unpacked script resource, whose instructions are stored
    /// with `encoding`.
    pub fn parse(d: &[u8], encoding: &Encoding) -> Result<Script> {
        let version = u32_at(d, 0x18)? as u16;
        ensure!(version == VERSION, "script: version {version:#x}, expected {VERSION:#x}");
        let id = u32_at(d, 0x10)?;
        let native_count = u32_at(d, 0xb8)?;
        let code = area(d, 0xe8, u32_at(d, 0xf8)? as usize)?.to_vec();
        let data = area(d, 0xf0, u32_at(d, 0xfc)? as usize)?.to_vec();
        let name_hash = u32_at(d, 0x114)?;
        let statics_size = u32_at(d, 0x118)?;
        let globals_size = u32_at(d, 0x128)?;
        let globals_align = u32_at(d, 0x12c)?;
        let source_raw = u32_at(d, 0x130)?;
        let source_offset = (source_raw != u32::MAX).then_some(source_raw);
        let count = u32_at(d, 0x140)? as usize;
        let mut modules = Vec::new();
        for (i, m) in area(d, 0x148, count.saturating_mul(0x18))?.chunks_exact(0x18).enumerate() {
            // Entry 0 is the script itself; the game fills it in when it loads.
            modules.push(if i == 0 { Module { name_hash, script: id } } else { Module { name_hash: u32_at(m, 0)?, script: u32_at(m, 8)? } });
        }
        Ok(Script {
            id,
            name_hash,
            type_count: u32_at(d, 0x28)?,
            native_count,
            statics_size,
            globals_size,
            globals_align,
            source_offset,
            modules,
            code,
            data,
            encoding: *encoding,
        })
    }

    /// The instructions in order, from the start of the code. Ends before the
    /// end of the code only at one that can't be decoded.
    pub fn instructions(&self) -> impl Iterator<Item = Instr> + '_ {
        let mut at = 0;
        std::iter::from_fn(move || {
            let i = decode(&self.encoding, &self.code, at)?;
            at += 2 + i.len as usize;
            Some(i)
        })
    }

    /// Resolve the target code offsets of a `0x9e` switch instruction from the
    /// script's data area. Each case `i` jumps to `instr.offset + 2 + table[i]`,
    /// where `table[i]` is a signed 32-bit little-endian offset at `data + table + i * 4`.
    pub fn switch_targets(&self, instr: &Instr) -> Option<Vec<i64>> {
        let Op::Switch { count, table } = instr.op() else { return None };
        let start = table as usize;
        let bytes = (count as usize).checked_mul(4)?;
        let slice = self.data.get(start..start.checked_add(bytes)?)?;
        let base = instr.offset as i64 + 2;
        Some(slice.chunks_exact(4).map(|c| base + i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as i64).collect())
    }

    /// Script id and code offset of a call from this script.
    pub fn resolve_call(&self, module: u8, target: u32) -> Option<(u32, u32)> {
        // Module 0 is the script itself even if it lists no modules.
        if module == 0 {
            return Some((self.id, target));
        }
        self.modules.get(module as usize).map(|m| (m.script, target))
    }

    /// Where functions start: the entry instructions, the direct call targets
    /// in this script and `called` (call targets from other scripts). A
    /// function without an entry instruction that is only called virtually is
    /// not found and reads as part of the one before it.
    pub fn function_starts(&self, called: impl IntoIterator<Item = u32>) -> Vec<usize> {
        let mut bounds = BTreeSet::new();
        let mut starts: BTreeSet<usize> = called.into_iter().map(|t| t as usize).collect();
        starts.insert(0);
        for i in self.instructions() {
            bounds.insert(i.offset);
            match i.op() {
                Op::Enter { .. } => {
                    starts.insert(i.offset);
                }
                Op::Call { module, target } if self.resolve_call(module, target).is_some_and(|c| c.0 == self.id) => {
                    starts.insert(target as usize);
                }
                _ => {}
            }
        }
        starts.intersection(&bounds).copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made-up constants, not the game's.
    const ENC: Encoding = Encoding { word_mul: 0x1235, byte_mul: 0x1b, byte_xor: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16] };

    /// Encode one instruction (the reverse of `decode`).
    fn enc(opcode: u16, operand: &[u8]) -> Vec<u8> {
        let inv16 = (0..=u16::MAX).find(|x| x.wrapping_mul(ENC.word_mul) == 1).unwrap();
        let inv8 = (0..=u8::MAX).find(|x| x.wrapping_mul(ENC.byte_mul) == 1).unwrap();
        let mut v = opcode.wrapping_mul(inv16).to_le_bytes().to_vec();
        v.extend(operand.iter().zip(ENC.byte_xor).map(|(b, k)| b.wrapping_mul(inv8) ^ k));
        v
    }

    const BYTE_MUL_DATA: usize = 0x100;
    const XOR_LOW_DATA: usize = 0x200;
    const XOR_HIGH_DATA: usize = 0x800_0000;

    /// The parts of a made-up executable that holds `ENC`: RVA and bytes.
    fn image() -> Vec<(usize, Vec<u8>)> {
        let half = |b: &[u8]| [b, &[0; 8]].concat();
        let mut v = vec![
            (BYTE_MUL_DATA, vec![ENC.byte_mul, 0]),
            (XOR_LOW_DATA, half(&ENC.byte_xor[..8])),
            (XOR_HIGH_DATA, half(&ENC.byte_xor[8..])),
        ];
        for (at, start) in WORD_MUL_AT {
            v.push((at, [start, &(ENC.word_mul as u32).to_le_bytes()].concat()));
        }
        for (sites, data) in [(&BYTE_MUL_AT[..], BYTE_MUL_DATA), (&XOR_LOW_AT[..], XOR_LOW_DATA), (&XOR_HIGH_AT[..], XOR_HIGH_DATA)] {
            for &(at, start) in sites {
                let offset = data as i32 - (at + start.len() + 4) as i32;
                v.push((at, [start, &offset.to_le_bytes()].concat()));
            }
        }
        v
    }

    fn read_image(image: &[(usize, Vec<u8>)]) -> Result<Encoding> {
        Encoding::read_with(&mut |rva, len| {
            let part = image.iter().find(|p| p.0 == rva).context("nothing there")?;
            Ok(part.1.get(..len).context("too short")?.to_vec())
        })
    }

    #[test]
    fn reads_the_encoding_from_an_executable() {
        // `Encoding` has no Debug, so that the constants can't end up in a log.
        assert!(read_image(&image()).unwrap() == ENC);
    }

    #[test]
    fn rejects_an_unexpected_executable() {
        let error = |edit: &dyn Fn(&mut Vec<(usize, Vec<u8>)>)| {
            let mut bad = image();
            edit(&mut bad);
            format!("{:#}", read_image(&bad).err().unwrap())
        };
        let set = |rva: usize, byte: usize, v: u8| {
            move |i: &mut Vec<(usize, Vec<u8>)>| i.iter_mut().find(|p| p.0 == rva).unwrap().1[byte] = v
        };
        for n in 0..image().len() {
            error(&|i| drop(i.remove(n)));
        }
        for (at, _) in [&WORD_MUL_AT[..], &BYTE_MUL_AT, &XOR_LOW_AT, &XOR_HIGH_AT].concat() {
            assert!(error(&set(at, 0, 0x90)).contains("not the expected instruction"));
        }
        assert!(error(&set(WORD_MUL_AT[1].0, 2, 1)).contains("different value"));
        // An even multiplier, and one that doesn't fit.
        for (byte, v) in [(2, 2), (4, 1)] {
            assert!(error(&|i| WORD_MUL_AT.iter().for_each(|w| set(w.0, byte, v)(i))).contains("word multiplier"));
        }
        assert!(error(&set(BYTE_MUL_DATA, 0, 2)).contains("byte multiplier"));
        assert!(error(&set(BYTE_MUL_DATA, 1, 1)).contains("byte multiplier"));
        assert!(error(&set(XOR_LOW_DATA, 15, 1)).contains("XOR bytes"));
        assert!(error(&|i| i.iter_mut().find(|p| p.0 == XOR_HIGH_DATA).unwrap().1.fill(0)).contains("XOR bytes"));
    }

    fn file_with_data(code: &[u8], data: &[u8], modules: &[(u32, u32)]) -> Vec<u8> {
        let mut d = vec![0u8; 0x180];
        let mut put = |o: usize, v: u32| d[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(0x10, 7);
        put(0x18, VERSION as u32);
        put(0xb8, 2);
        put(0xe8, BASE as u32 + 0x180);
        put(0xf8, code.len() as u32);
        if !data.is_empty() {
            put(0xf0, BASE as u32 + 0x180 + code.len() as u32);
            put(0xfc, data.len() as u32);
        }
        put(0x114, 0x1234);
        put(0x118, 0x40);
        put(0x128, 0x10);
        put(0x12c, 8);
        put(0x130, u32::MAX);
        put(0x140, modules.len() as u32);
        put(0x148, BASE as u32 + 0x180 + code.len() as u32 + data.len() as u32);
        d.extend(code);
        d.extend(data);
        for (name, script) in modules {
            for v in [*name, 0, *script, 0, 0, 0] {
                d.extend(v.to_le_bytes());
            }
        }
        d
    }

    fn file(code: &[u8], modules: &[(u32, u32)]) -> Vec<u8> {
        file_with_data(code, &[], modules)
    }

    #[test]
    fn decodes_operands() {
        let code = [
            enc(0x2e, &0xdead_beefu32.to_le_bytes()),
            enc(0x8b, &[0x10, 0x20, 0x30, 0, 2, 1]),
            enc(0x9d, &[0xfe]),
            enc(0x1f9, &[9; 16]),
            enc(0xa5, &12i32.to_le_bytes()),
            enc(0x1c7, &[1, 0x20, 0, 0, 0]),
            enc(0x25, &[]),
        ]
        .concat();
        let s = Script::parse(&file(&code, &[]), &ENC).unwrap();
        assert_eq!(s.native_count, 2);
        assert_eq!(s.statics_size, 0x40);
        assert_eq!(s.globals_size, 0x10);
        assert_eq!(s.globals_align, 8);
        assert_eq!(s.source_offset, None);
        let i: Vec<_> = s.instructions().collect();
        assert_eq!(i.len(), 7);
        assert_eq!(i[0].op(), Op::Const(0xdead_beef));
        assert_eq!(i[0].mnemonic(), "const.u32");
        assert_eq!(i[1].op(), Op::Native { rva: 0x30_2010, args: 2, results: 1 });
        // -2 from the first operand byte is the instruction itself.
        assert_eq!(i[2].op(), Op::Jump(i[2].offset as i64));
        assert_eq!(i[3].operand(), &[9; 16]);
        assert_eq!(i[3].mnemonic(), "hotpatch");
        assert_eq!(i[4].op(), Op::Branch { cond: BranchCond::Eq32, target: i[4].offset as i64 + 2 + 12 });
        assert_eq!(i[5].op(), Op::LoadGlobal { module: 1, offset: 0x20 });
        assert_eq!(i[5].mnemonic(), "ldgfld.u32");
        assert_eq!(i[6].op(), Op::Const(4));
        assert_eq!(i[6].mnemonic(), "const.4");
    }

    #[test]
    fn decodes_switch_targets() {
        // Switch at offset 0 (len 2 + 8 = 10), followed by two 2-byte returns at 10 and 12.
        let mut op = [0u8; 8];
        op[..4].copy_from_slice(&2u32.to_le_bytes());
        op[4..8].copy_from_slice(&4u32.to_le_bytes()); // table at data+4
        let code = [enc(0x9e, &op), enc(0x90, &[]), enc(0x90, &[])].concat();
        // Targets count from offset + 2 = 2, so +8 -> 10 and +10 -> 12.
        let data = [0u32, 8, 10].into_iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        let s = Script::parse(&file_with_data(&code, &data, &[]), &ENC).unwrap();
        let ins = s.instructions().next().unwrap();
        assert_eq!(s.switch_targets(&ins), Some(vec![10, 12]));
    }

    #[test]
    fn extracts_native_hash_from_stub() {
        // Synthetic native wrapper stub: cmp dword [rcx+0x10], 0; mov rsi, rcx; js +4; nop*4; mov rax, [rsi]; movabs rcx, 0x1122334455667788
        let mut stub = vec![0x56, 0x57, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce, 0x78, 0x04, 0x90, 0x90, 0x90, 0x90, 0x48, 0x8b, 0x06, 0x48, 0xb9];
        stub.extend(0x1122_3344_5566_7788u64.to_le_bytes());
        assert_eq!(native_hash_from_bytes(&stub), Some(0x1122_3344_5566_7788));
        assert_eq!(native_hash_from_bytes(&[0x90; 16]), None);
    }

    #[test]
    fn all_opcodes_have_names() {
        assert_eq!(OPCODE_NAMES.len(), OPERAND_LEN.len());
        assert!(OPCODE_NAMES.iter().all(|n| !n.is_empty()));
    }

    #[test]
    fn functions_and_modules() {
        // 0 entry, 3 call to 12, 10 return, 12 return (a function without an
        // entry), 14 entry, 17 call into the other script.
        let code = [enc(0x83, &[0]), enc(0x85, &[0, 12, 0, 0, 0]), enc(0x90, &[]), enc(0x90, &[]), enc(0x83, &[0]), enc(0x86, &[1, 0, 0])].concat();
        let s = Script::parse(&file(&code, &[(0, 0), (0x55, 99)]), &ENC).unwrap();
        // 5 is not the start of an instruction, so it is dropped.
        assert_eq!(s.function_starts([5]), [0, 12, 14]);
        assert_eq!(s.resolve_call(0, 4), Some((7, 4)));
        assert_eq!(s.resolve_call(1, 4), Some((99, 4)));
        assert_eq!(s.resolve_call(2, 4), None);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(Script::parse(&[0; 8], &ENC).is_err());
        let mut d = file(&[], &[]);
        d[0x18] = 1;
        assert!(Script::parse(&d, &ENC).is_err());
        // A code pointer outside the file.
        let mut d = file(&[0, 0], &[]);
        d[0xe8 + 4] = 1;
        assert!(Script::parse(&d, &ENC).is_err());
        // An unknown opcode, and an instruction cut off by the end.
        assert_eq!(decode(&ENC, &enc(600, &[]), 0), None);
        assert_eq!(decode(&ENC, &enc(0x2e, &[1, 2]), 0), None);
        assert_eq!(decode(&ENC, &[], 0), None);
    }
}
