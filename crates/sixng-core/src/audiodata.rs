//! Structured decoders for the 5 auxiliary `0x045a88ea` RAGE audio metadata schemas:
//!
//! - **Schema 25 (`Curves`)**: all 12 curve classes (`LinearRise`, `Linear`, `LinearDb`,
//!   `PiecewiseLinear`, `Exponential`, `ValueTable`, `EqualPower`, `Decay`,
//!   `DistanceAttenuation`, `Constant`, `StepCurve`, `KeyedTable`, `PiecewiseBezier`)
//!   plus a curve evaluator (`AudioCurve::eval`).
//! - **Schema 41 (`Categories`)**: the rooted audio mixing category hierarchy
//!   (volume mB, pitch cents, LPF/HPF Hz, distance/occlusion scalars, and child links).
//! - **Schema 20 (`ModularSynth` / RAGE AMP)**: `SynthPreset` (`cls=1`) parameter tables
//!   and compiled `ModularSynthAsset` (`cls=3`) DSP bytecode headers, float constant pools,
//!   and named variables.
//! - **Schema 61 (`DynamicMixer`)**: `MixPatch` (`cls=1`) category & submix mix overrides,
//!   `MixScene` (`cls=3`) primary/secondary patch bindings, and `MixGroup` (`cls=13`) lists.
//! - **Schema 26 (`AudioConfig`)**: float constants (`cls=2`), config entries (`cls=8`),
//!   8-slot hash lists (`cls=13`), submix routes (`cls=16`), compressor (`cls=17`),
//!   EQ (`cls=19`), weighted hash-float tables (`cls=26`), and reverb/DSP presets (`cls=29`).

use crate::audiometa::{
    self, is_audio_meta, AudioMeta, SCHEMA_AUDIO_CONFIG, SCHEMA_CATEGORIES, SCHEMA_CURVES, SCHEMA_DYNAMIC_MIXER, SCHEMA_MODULAR_SYNTH,
};
use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::scan;
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

fn ru16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}
fn ri16(b: &[u8], off: usize) -> Option<i16> {
    Some(i16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}
fn ru32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}
fn rf32(b: &[u8], off: usize) -> Option<f32> {
    Some(f32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}
fn ru24(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 3)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], 0]))
}

fn obj_slice<'a>(file: &'a [u8], o: &audiometa::Object) -> Option<&'a [u8]> {
    let s = 8usize.checked_add(o.offset as usize)?;
    let e = s.checked_add(o.size as usize)?;
    file.get(s..e)
}

// ============================================================================
// Schema 25: Curves
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CurveData {
    LinearRise { min_in: f32, max_in: f32, param: f32 },
    Linear { min_in: f32, max_in: f32, left_y: f32, right_y: f32, clamp_min: f32, clamp_max: f32 },
    LinearDb { params: [f32; 6] },
    PiecewiseLinear { min_in: f32, max_in: f32, points: Vec<[f32; 2]> },
    Exponential { min_in: f32, max_in: f32, mode: u32 },
    ValueTable { min_in: f32, max_in: f32, values: Vec<f32> },
    EqualPower { min_in: f32, max_in: f32, p1: f32, p2: f32 },
    Decay { min_in: f32, max_in: f32, exponent: f32 },
    DistanceAttenuation { params: [f32; 7] },
    Constant { min_in: f32, value: f32 },
    StepCurve { min_in: f32, max_in: f32, values: Vec<f32> },
    KeyedTable { entries: Vec<(u32, f32)> },
    PiecewiseBezier { min_in: f32, max_in: f32, points: Vec<[f32; 2]>, controls: Vec<[f32; 2]> },
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioCurve {
    pub hash: String,
    pub class: u8,
    pub flags: u32,
    #[serde(flatten)]
    pub data: CurveData,
}

impl AudioCurve {
    /// Evaluate common curve classes at input `x` (returns `None` for non-scalar tables).
    pub fn eval(&self, x: f32) -> Option<f32> {
        match &self.data {
            CurveData::Constant { value, .. } => Some(*value),
            CurveData::Linear { min_in, max_in, left_y, right_y, .. } => {
                let span = max_in - min_in;
                if span.abs() < 1e-12 {
                    return Some(*left_y);
                }
                let t = ((x - min_in) / span).clamp(0.0, 1.0);
                Some(left_y + t * (right_y - left_y))
            }
            CurveData::PiecewiseLinear { points, .. } => {
                if points.is_empty() {
                    return None;
                }
                if x <= points[0][0] {
                    return Some(points[0][1]);
                }
                for w in points.windows(2) {
                    if x <= w[1][0] {
                        let span = w[1][0] - w[0][0];
                        let t = if span.abs() < 1e-12 { 0.0 } else { (x - w[0][0]) / span };
                        return Some(w[0][1] + t * (w[1][1] - w[0][1]));
                    }
                }
                Some(points.last().unwrap()[1])
            }
            CurveData::PiecewiseBezier { points, controls, .. } => {
                if points.is_empty() {
                    return None;
                }
                if x <= points[0][0] {
                    return Some(points[0][1]);
                }
                for (i, w) in points.windows(2).enumerate() {
                    if x <= w[1][0] {
                        let span = w[1][0] - w[0][0];
                        let t = if span.abs() < 1e-12 { 0.0 } else { ((x - w[0][0]) / span).clamp(0.0, 1.0) };
                        if let Some(ctrl) = controls.get(i) {
                            let u = 1.0 - t;
                            return Some(u * u * w[0][1] + 2.0 * u * t * ctrl[1] + t * t * w[1][1]);
                        }
                        return Some(w[0][1] + t * (w[1][1] - w[0][1]));
                    }
                }
                Some(points.last().unwrap()[1])
            }
            CurveData::ValueTable { min_in, max_in, values } | CurveData::StepCurve { min_in, max_in, values } => {
                if values.is_empty() {
                    return None;
                }
                let span = max_in - min_in;
                let t = if span.abs() < 1e-12 { 0.0 } else { ((x - min_in) / span).clamp(0.0, 1.0) };
                let idx = ((t * (values.len() - 1) as f32).round() as usize).min(values.len() - 1);
                Some(values[idx])
            }
            _ => None,
        }
    }
}

/// Decode all curves from a `SCHEMA_CURVES` (25) metadata file.
pub fn decode_curves(file: &[u8], meta: &AudioMeta) -> (Vec<AudioCurve>, usize) {
    if meta.schema != SCHEMA_CURVES {
        return (Vec::new(), 0);
    }
    let mut out = Vec::with_capacity(meta.objects.len());
    let mut failed = 0usize;
    for o in &meta.objects {
        let Some(d) = obj_slice(file, o) else {
            failed += 1;
            continue;
        };
        if d.len() < 8 {
            failed += 1;
            continue;
        }
        let flags = ru32(d, 1).unwrap_or(0);
        let parsed = match o.class {
            1 if d.len() == 20 => Some(CurveData::LinearRise {
                min_in: rf32(d, 8).unwrap(),
                max_in: rf32(d, 12).unwrap(),
                param: rf32(d, 16).unwrap(),
            }),
            2 if d.len() == 32 => Some(CurveData::Linear {
                min_in: rf32(d, 8).unwrap(),
                max_in: rf32(d, 12).unwrap(),
                left_y: rf32(d, 16).unwrap(),
                right_y: rf32(d, 20).unwrap(),
                clamp_min: rf32(d, 24).unwrap(),
                clamp_max: rf32(d, 28).unwrap(),
            }),
            3 if d.len() == 32 => Some(CurveData::LinearDb {
                params: [
                    rf32(d, 8).unwrap(),
                    rf32(d, 12).unwrap(),
                    rf32(d, 16).unwrap(),
                    rf32(d, 20).unwrap(),
                    rf32(d, 24).unwrap(),
                    rf32(d, 28).unwrap(),
                ],
            }),
            4 if d.len() >= 20 => {
                let n = ru32(d, 16).unwrap() as usize;
                if d.len() == 20 + 8 * n {
                    let points = (0..n).map(|i| [rf32(d, 20 + 8 * i).unwrap(), rf32(d, 24 + 8 * i).unwrap()]).collect();
                    Some(CurveData::PiecewiseLinear { min_in: rf32(d, 8).unwrap(), max_in: rf32(d, 12).unwrap(), points })
                } else {
                    None
                }
            }
            5 if d.len() == 20 => Some(CurveData::Exponential {
                min_in: rf32(d, 8).unwrap(),
                max_in: rf32(d, 12).unwrap(),
                mode: ru32(d, 16).unwrap(),
            }),
            6 if d.len() >= 20 => {
                let n = ru32(d, 16).unwrap() as usize;
                if d.len() == 20 + 4 * n {
                    let values = (0..n).map(|i| rf32(d, 20 + 4 * i).unwrap()).collect();
                    Some(CurveData::ValueTable { min_in: rf32(d, 8).unwrap(), max_in: rf32(d, 12).unwrap(), values })
                } else {
                    None
                }
            }
            7 if d.len() == 24 => Some(CurveData::EqualPower {
                min_in: rf32(d, 8).unwrap(),
                max_in: rf32(d, 12).unwrap(),
                p1: rf32(d, 16).unwrap(),
                p2: rf32(d, 20).unwrap(),
            }),
            8 if d.len() == 20 => Some(CurveData::Decay {
                min_in: rf32(d, 8).unwrap(),
                max_in: rf32(d, 12).unwrap(),
                exponent: rf32(d, 16).unwrap(),
            }),
            10 if d.len() == 36 => Some(CurveData::DistanceAttenuation {
                params: [
                    rf32(d, 8).unwrap(),
                    rf32(d, 12).unwrap(),
                    rf32(d, 16).unwrap(),
                    rf32(d, 20).unwrap(),
                    rf32(d, 24).unwrap(),
                    rf32(d, 28).unwrap(),
                    rf32(d, 32).unwrap(),
                ],
            }),
            13 if d.len() == 16 => Some(CurveData::Constant { min_in: rf32(d, 8).unwrap(), value: rf32(d, 12).unwrap() }),
            15 if d.len() >= 20 => {
                let n = ru32(d, 16).unwrap() as usize;
                if d.len() == 20 + 4 * n {
                    let values = (0..n).map(|i| rf32(d, 20 + 4 * i).unwrap()).collect();
                    Some(CurveData::StepCurve { min_in: rf32(d, 8).unwrap(), max_in: rf32(d, 12).unwrap(), values })
                } else {
                    None
                }
            }
            16 if d.len() >= 12 => {
                let n = ru32(d, 8).unwrap() as usize;
                if d.len() == 12 + 8 * n {
                    let entries = (0..n).map(|i| (ru32(d, 12 + 8 * i).unwrap(), rf32(d, 16 + 8 * i).unwrap())).collect();
                    Some(CurveData::KeyedTable { entries })
                } else {
                    None
                }
            }
            17 if d.len() >= 24 => {
                let n_pts = ru32(d, 16).unwrap() as usize;
                let bez_off = 20usize.saturating_add(8 * n_pts);
                if bez_off + 4 <= d.len() {
                    let n_bez = ru32(d, bez_off).unwrap() as usize;
                    if d.len() == bez_off + 4 + 8 * n_bez {
                        let points = (0..n_pts).map(|i| [rf32(d, 20 + 8 * i).unwrap(), rf32(d, 24 + 8 * i).unwrap()]).collect();
                        let controls = (0..n_bez).map(|i| [rf32(d, bez_off + 4 + 8 * i).unwrap(), rf32(d, bez_off + 8 + 8 * i).unwrap()]).collect();
                        Some(CurveData::PiecewiseBezier { min_in: rf32(d, 8).unwrap(), max_in: rf32(d, 12).unwrap(), points, controls })
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(data) = parsed {
            out.push(AudioCurve { hash: o.hash.clone(), class: o.class, flags, data });
        } else {
            failed += 1;
        }
    }
    (out, failed)
}

// ============================================================================
// Schema 41: Categories
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct AudioCategory {
    pub hash: String,
    pub flags: u32,
    pub volume_mb: i16,
    pub pitch_cents: i16,
    pub lpf_hz: u16,
    pub hpf_hz: u16,
    pub distance_rolloff_pct: u16,
    pub occlusion_pct: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
}

/// Decode the rooted audio mixing category tree from a `SCHEMA_CATEGORIES` (41) file.
pub fn decode_categories(file: &[u8], meta: &AudioMeta) -> (Vec<AudioCategory>, Vec<String>, usize) {
    if meta.schema != SCHEMA_CATEGORIES {
        return (Vec::new(), Vec::new(), 0);
    }
    let mut out = Vec::with_capacity(meta.objects.len());
    let mut parent_of: HashMap<String, String> = HashMap::new();
    let mut all_hashes: HashSet<String> = HashSet::new();
    let mut failed = 0usize;

    for o in &meta.objects {
        let Some(d) = obj_slice(file, o) else {
            failed += 1;
            continue;
        };
        if o.class != 0 || d.len() < 78 {
            failed += 1;
            continue;
        }
        let n_children = d[77] as usize;
        if d.len() != 78 + 4 * n_children {
            failed += 1;
            continue;
        }
        let mut children = Vec::with_capacity(n_children);
        for i in 0..n_children {
            let ch = format!("{:08x}", ru32(d, 78 + 4 * i).unwrap());
            parent_of.insert(ch.clone(), o.hash.clone());
            children.push(ch);
        }
        all_hashes.insert(o.hash.clone());
        out.push(AudioCategory {
            hash: o.hash.clone(),
            flags: ru32(d, 1).unwrap_or(0),
            volume_mb: ri16(d, 8).unwrap_or(0),
            pitch_cents: ri16(d, 10).unwrap_or(0),
            lpf_hz: ru16(d, 12).unwrap_or(0),
            hpf_hz: ru16(d, 14).unwrap_or(0),
            distance_rolloff_pct: ru16(d, 24).unwrap_or(100),
            occlusion_pct: ru16(d, 34).unwrap_or(100),
            parent: None,
            children,
        });
    }

    let mut roots = Vec::new();
    for cat in &mut out {
        if let Some(p) = parent_of.get(&cat.hash) {
            cat.parent = Some(p.clone());
        } else if all_hashes.contains(&cat.hash) {
            roots.push(cat.hash.clone());
        }
    }
    roots.sort();
    (out, roots, failed)
}

// ============================================================================
// Schema 20: ModularSynth (RAGE AMP)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct SynthPresetVar {
    pub hash: String,
    pub value: f32,
    pub variance: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SynthPreset {
    pub hash: String,
    pub flags: u32,
    pub variables: Vec<SynthPresetVar>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SynthAssetVar {
    pub hash: String,
    pub initial_value: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModularSynthAsset {
    pub hash: String,
    pub flags: u32,
    pub num_outputs: u32,
    pub num_inputs: u32,
    pub num_buffers: u32,
    pub output_buffers: [u8; 4],
    pub program_bytes: usize,
    pub num_state_blocks: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub constants: Vec<f32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<SynthAssetVar>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ModularSynthData {
    pub presets: Vec<SynthPreset>,
    pub assets: Vec<ModularSynthAsset>,
    pub sample_buffers: usize,
    pub other_objects: usize,
    pub failed: usize,
}

/// Decode `SynthPreset` (`cls=1`) and `ModularSynthAsset` (`cls=3`) objects from a `SCHEMA_MODULAR_SYNTH` (20) file.
pub fn decode_modular_synth(file: &[u8], meta: &AudioMeta) -> ModularSynthData {
    let mut out = ModularSynthData::default();
    if meta.schema != SCHEMA_MODULAR_SYNTH {
        return out;
    }
    for o in &meta.objects {
        let Some(d) = obj_slice(file, o) else {
            out.failed += 1;
            continue;
        };
        if d.len() < 6 {
            out.failed += 1;
            continue;
        }
        let flags = ru32(d, 1).unwrap_or(0);
        match o.class {
            1 => {
                let n = d[5] as usize;
                let end = 6 + 12 * n;
                if end <= d.len() && d.len() - end <= 3 {
                    let mut variables = Vec::with_capacity(n);
                    for i in 0..n {
                        let base = 6 + 12 * i;
                        variables.push(SynthPresetVar {
                            hash: format!("{:08x}", ru32(d, base).unwrap()),
                            value: rf32(d, base + 4).unwrap(),
                            variance: rf32(d, base + 8).unwrap(),
                        });
                    }
                    out.presets.push(SynthPreset { hash: o.hash.clone(), flags, variables });
                } else {
                    out.failed += 1;
                }
            }
            3 => {
                if d.len() < 41 {
                    out.failed += 1;
                    continue;
                }
                let num_outputs = ru32(d, 5).unwrap();
                let num_inputs = ru32(d, 9).unwrap();
                let num_buffers = ru32(d, 13).unwrap();
                let output_buffers = [d[17], d[18], d[19], d[20]];
                let program_bytes = ru32(d, 21).unwrap() as usize;
                let num_state_blocks = ru32(d, 25).unwrap();
                let Some(mut p) = 37usize.checked_add(program_bytes) else {
                    out.failed += 1;
                    continue;
                };
                if p + 4 > d.len() {
                    out.failed += 1;
                    continue;
                }
                let n_const = ru32(d, p).unwrap() as usize;
                p += 4;
                if p + 4 * n_const + 4 > d.len() {
                    out.failed += 1;
                    continue;
                }
                let constants = (0..n_const).map(|i| rf32(d, p + 4 * i).unwrap()).collect();
                p += 4 * n_const;
                let n_vars = ru32(d, p).unwrap() as usize;
                p += 4;
                if p + 8 * n_vars > d.len() {
                    out.failed += 1;
                    continue;
                }
                let variables = (0..n_vars)
                    .map(|i| SynthAssetVar {
                        hash: format!("{:08x}", ru32(d, p + 8 * i).unwrap()),
                        initial_value: rf32(d, p + 8 * i + 4).unwrap(),
                    })
                    .collect();
                out.assets.push(ModularSynthAsset {
                    hash: o.hash.clone(),
                    flags,
                    num_outputs,
                    num_inputs,
                    num_buffers,
                    output_buffers,
                    program_bytes,
                    num_state_blocks,
                    constants,
                    variables,
                });
            }
            2 => out.sample_buffers += 1,
            _ => out.other_objects += 1,
        }
    }
    out
}

// ============================================================================
// Schema 61: DynamicMixer
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct MixOverride {
    /// Category name hash (for `categories`) or submix index (for `submixes`).
    pub target: String,
    pub volume_mb: i16,
    pub lpf_hz: u16,
    pub hpf_hz: u16,
    pub pitch_cents: i16,
    pub scalars: [f32; 4],
}

#[derive(Debug, Clone, Serialize)]
pub struct MixPatch {
    pub hash: String,
    pub flags: u32,
    pub fade_in_ms: u16,
    pub fade_out_ms: u16,
    pub base_hash: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<MixOverride>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub submixes: Vec<MixOverride>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MixSceneBinding {
    pub patch_index: u32,
    pub group_index: u32,
    pub condition_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MixScene {
    pub hash: String,
    pub flags: u32,
    pub enter_ref: u32,
    pub exit_ref: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub primary_patches: Vec<MixSceneBinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_refs: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub secondary_patches: Vec<MixSceneBinding>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MixGroup {
    pub hash: String,
    pub flags: u32,
    pub parent_ref: u32,
    pub aux_ref: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DynamicMixerData {
    pub patches: Vec<MixPatch>,
    pub scenes: Vec<MixScene>,
    pub groups: Vec<MixGroup>,
    pub other_classes: BTreeMap<u8, usize>,
    pub failed: usize,
}

fn parse_mix_override(d: &[u8], off: usize, hex_target: bool) -> Option<MixOverride> {
    if off + 28 > d.len() {
        return None;
    }
    let t = ru32(d, off)?;
    Some(MixOverride {
        target: if hex_target { format!("{t:08x}") } else { t.to_string() },
        volume_mb: ri16(d, off + 4)?,
        lpf_hz: ru16(d, off + 6)?,
        hpf_hz: ru16(d, off + 8)?,
        pitch_cents: ri16(d, off + 10)?,
        scalars: [rf32(d, off + 12)?, rf32(d, off + 16)?, rf32(d, off + 20)?, rf32(d, off + 24)?],
    })
}

/// Decode `MixPatch` (`cls=1`), `MixScene` (`cls=3`), and `MixGroup` (`cls=13`) from `SCHEMA_DYNAMIC_MIXER` (61).
pub fn decode_dynamic_mixer(file: &[u8], meta: &AudioMeta) -> DynamicMixerData {
    let mut out = DynamicMixerData::default();
    if meta.schema != SCHEMA_DYNAMIC_MIXER {
        return out;
    }
    for o in &meta.objects {
        let Some(d) = obj_slice(file, o) else {
            out.failed += 1;
            continue;
        };
        if d.len() < 5 {
            out.failed += 1;
            continue;
        }
        let flags = ru32(d, 1).unwrap_or(0);
        match o.class {
            1 => {
                if d.len() < 72 {
                    out.failed += 1;
                    continue;
                }
                let n_cat = d[70] as usize;
                let sub_off = 71 + 28 * n_cat;
                if sub_off >= d.len() {
                    out.failed += 1;
                    continue;
                }
                let n_sub = d[sub_off] as usize;
                let end = sub_off + 1 + 28 * n_sub;
                if end > d.len() || d.len() - end > 3 {
                    out.failed += 1;
                    continue;
                }
                let categories = (0..n_cat).filter_map(|i| parse_mix_override(d, 71 + 28 * i, true)).collect();
                let submixes = (0..n_sub).filter_map(|i| parse_mix_override(d, sub_off + 1 + 28 * i, false)).collect();
                out.patches.push(MixPatch {
                    hash: o.hash.clone(),
                    flags,
                    fade_in_ms: ru16(d, 5).unwrap_or(0),
                    fade_out_ms: ru16(d, 7).unwrap_or(0),
                    base_hash: format!("{:08x}", ru32(d, 25).unwrap_or(0)),
                    categories,
                    submixes,
                });
            }
            3 => {
                if d.len() < 21 {
                    out.failed += 1;
                    continue;
                }
                let enter_ref = ru32(d, 9).unwrap();
                let exit_ref = ru32(d, 13).unwrap();
                let n1 = d[18] as usize;
                let mut p = 19 + 12 * n1;
                if p + 2 > d.len() {
                    out.failed += 1;
                    continue;
                }
                let primary_patches = (0..n1)
                    .map(|i| {
                        let b = 19 + 12 * i;
                        MixSceneBinding {
                            patch_index: ru32(d, b).unwrap(),
                            group_index: ru32(d, b + 4).unwrap(),
                            condition_hash: format!("{:08x}", ru32(d, b + 8).unwrap()),
                        }
                    })
                    .collect();
                let n_grp = d[p] as usize;
                p += 1;
                if p + 4 * n_grp + 1 > d.len() {
                    out.failed += 1;
                    continue;
                }
                let group_refs = (0..n_grp).map(|i| ru32(d, p + 4 * i).unwrap()).collect();
                p += 4 * n_grp;
                let n2 = d[p] as usize;
                p += 1;
                let end = p + 12 * n2;
                if end > d.len() || d.len() - end > 3 {
                    out.failed += 1;
                    continue;
                }
                let secondary_patches = (0..n2)
                    .map(|i| {
                        let b = p + 12 * i;
                        MixSceneBinding {
                            patch_index: ru32(d, b).unwrap(),
                            group_index: ru32(d, b + 4).unwrap(),
                            condition_hash: format!("{:08x}", ru32(d, b + 8).unwrap()),
                        }
                    })
                    .collect();
                out.scenes.push(MixScene {
                    hash: o.hash.clone(),
                    flags,
                    enter_ref,
                    exit_ref,
                    primary_patches,
                    group_refs,
                    secondary_patches,
                });
            }
            13 => {
                if d.len() < 17 {
                    out.failed += 1;
                    continue;
                }
                let n = ru32(d, 13).unwrap() as usize;
                let end = 17 + 8 * n;
                if end > d.len() || d.len() - end > 3 {
                    out.failed += 1;
                    continue;
                }
                let entries = (0..n)
                    .map(|i| {
                        let b = 17 + 8 * i;
                        (format!("{:08x}", ru32(d, b).unwrap()), format!("{:08x}", ru32(d, b + 4).unwrap()))
                    })
                    .collect();
                out.groups.push(MixGroup {
                    hash: o.hash.clone(),
                    flags,
                    parent_ref: ru32(d, 5).unwrap(),
                    aux_ref: ru32(d, 9).unwrap(),
                    entries,
                });
            }
            c => {
                *out.other_classes.entry(c).or_insert(0) += 1;
            }
        }
    }
    out
}

// ============================================================================
// Schema 26: AudioConfig
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AudioConfigEntry {
    FloatConstant { hash: String, id: u32, value: f32 },
    ConfigPair { hash: String, id: u32, hash_a: String, hash_b: String },
    HashList { hash: String, id: u32, hashes: Vec<String> },
    SubmixRoute { hash: String, id: u32, flags: u32, target_index: u32, aux: u32 },
    CompressorPreset { hash: String, id: u32, params: Vec<f32> },
    EqPreset { hash: String, id: u32, params: Vec<f32> },
    WeightedTable { hash: String, id: u32, entries: Vec<(String, f32)> },
    ReverbPreset { hash: String, id: u32, params: Vec<f32> },
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AudioConfigData {
    pub entries: Vec<AudioConfigEntry>,
    pub bank_list_entries: usize,
    pub other_classes: BTreeMap<u8, usize>,
    pub failed: usize,
}

/// Decode configuration constants, hash lists, weighted tables, and DSP presets from `SCHEMA_AUDIO_CONFIG` (26).
pub fn decode_audio_config(file: &[u8], meta: &AudioMeta) -> AudioConfigData {
    let mut out = AudioConfigData::default();
    if meta.schema != SCHEMA_AUDIO_CONFIG {
        return out;
    }
    if let Some(bl) = audiometa::bank_list(file, meta) {
        out.bank_list_entries = bl.len();
    }
    for o in &meta.objects {
        let Some(d) = obj_slice(file, o) else {
            out.failed += 1;
            continue;
        };
        if d.len() < 8 {
            out.failed += 1;
            continue;
        }
        let id = ru24(d, 1).unwrap_or(0);
        match o.class {
            2 if d.len() == 12 => {
                out.entries.push(AudioConfigEntry::FloatConstant { hash: o.hash.clone(), id, value: rf32(d, 8).unwrap() });
            }
            8 if d.len() == 44 => {
                out.entries.push(AudioConfigEntry::ConfigPair {
                    hash: o.hash.clone(),
                    id,
                    hash_a: format!("{:08x}", ru32(d, 20).unwrap()),
                    hash_b: format!("{:08x}", ru32(d, 32).unwrap()),
                });
            }
            13 if d.len() == 48 => {
                let count = (ru32(d, 8).unwrap() as usize).min(8);
                let hashes = (0..count)
                    .map(|i| ru32(d, 12 + 4 * i).unwrap())
                    .filter(|&h| h != 0xffff_fffe)
                    .map(|h| format!("{h:08x}"))
                    .collect();
                out.entries.push(AudioConfigEntry::HashList { hash: o.hash.clone(), id, hashes });
            }
            16 if d.len() == 28 => {
                out.entries.push(AudioConfigEntry::SubmixRoute {
                    hash: o.hash.clone(),
                    id,
                    flags: ru32(d, 8).unwrap(),
                    target_index: ru32(d, 12).unwrap(),
                    aux: ru32(d, 20).unwrap(),
                });
            }
            17 if d.len() == 72 => {
                let params = (12..72).step_by(4).map(|off| rf32(d, off).unwrap()).collect();
                out.entries.push(AudioConfigEntry::CompressorPreset { hash: o.hash.clone(), id, params });
            }
            19 if d.len() == 80 => {
                let params = (12..80).step_by(4).map(|off| rf32(d, off).unwrap()).collect();
                out.entries.push(AudioConfigEntry::EqPreset { hash: o.hash.clone(), id, params });
            }
            26 if d.len() >= 12 => {
                let n = ru32(d, 8).unwrap() as usize;
                if d.len() == 12 + 8 * n {
                    let entries = (0..n)
                        .map(|i| (format!("{:08x}", ru32(d, 12 + 8 * i).unwrap()), rf32(d, 16 + 8 * i).unwrap()))
                        .collect();
                    out.entries.push(AudioConfigEntry::WeightedTable { hash: o.hash.clone(), id, entries });
                } else {
                    out.failed += 1;
                }
            }
            29 if d.len() == 128 => {
                let params = (12..128).step_by(4).map(|off| rf32(d, off).unwrap()).collect();
                out.entries.push(AudioConfigEntry::ReverbPreset { hash: o.hash.clone(), id, params });
            }
            27 => {} // Handled via bank_list above.
            c => {
                *out.other_classes.entry(c).or_insert(0) += 1;
            }
        }
    }
    out
}

// ============================================================================
// Archive-level extraction
// ============================================================================

#[derive(Debug, Clone, Default, Serialize)]
pub struct AudioSystemsSummary {
    pub files_scanned: usize,
    pub curves_files: usize,
    pub curves_decoded: usize,
    pub curves_failed: usize,
    pub curve_classes: BTreeMap<u8, usize>,
    pub categories_files: usize,
    pub categories_decoded: usize,
    pub categories_failed: usize,
    pub category_roots: Vec<String>,
    pub modular_synth_files: usize,
    pub synth_presets: usize,
    pub synth_assets: usize,
    pub synth_sample_buffers: usize,
    pub synth_failed: usize,
    pub dynamic_mixer_files: usize,
    pub mix_patches: usize,
    pub mix_scenes: usize,
    pub mix_groups: usize,
    pub mix_failed: usize,
    pub audio_config_files: usize,
    pub config_entries: usize,
    pub config_bank_list_entries: usize,
    pub config_failed: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AudioSystemsDump {
    pub summary: AudioSystemsSummary,
    pub curves: Vec<AudioCurve>,
    pub categories: Vec<AudioCategory>,
    pub synth_presets: Vec<SynthPreset>,
    pub synth_assets: Vec<ModularSynthAsset>,
    pub mix_patches: Vec<MixPatch>,
    pub mix_scenes: Vec<MixScene>,
    pub mix_groups: Vec<MixGroup>,
    pub config_entries: Vec<AudioConfigEntry>,
}

/// Scan an indexed archive for schemas 20, 25, 26, 41, and 61 and decode all auxiliary audio systems.
pub fn extract_from_archive(work: &Path, archive: &ArchiveInfo) -> Result<AudioSystemsDump> {
    let idx_path = work.join("index").join(format!("{}.json", crate::game::index_stem(&archive.id)));
    let ix: scan::ArchiveIndex = serde_json::from_slice(&std::fs::read(&idx_path)?)?;
    let mut dump = AudioSystemsDump::default();

    for e in ix.entries.iter().filter(|e| e.kind == Kind::Bin) {
        let Ok(raw) = scan::read_entry(&archive.path, e) else { continue };
        if !is_audio_meta(&raw) {
            continue;
        }
        let Some(schema) = ru32(&raw, 0) else { continue };
        if !matches!(schema, SCHEMA_CURVES | SCHEMA_CATEGORIES | SCHEMA_MODULAR_SYNTH | SCHEMA_DYNAMIC_MIXER | SCHEMA_AUDIO_CONFIG) {
            continue;
        }
        let Ok(meta) = audiometa::parse(&raw) else { continue };
        match meta.schema {
            SCHEMA_CURVES => {
                dump.summary.files_scanned += 1;
                dump.summary.curves_files += 1;
                let (curves, failed) = decode_curves(&raw, &meta);
                dump.summary.curves_decoded += curves.len();
                dump.summary.curves_failed += failed;
                for c in &curves {
                    *dump.summary.curve_classes.entry(c.class).or_insert(0) += 1;
                }
                dump.curves.extend(curves);
            }
            SCHEMA_CATEGORIES => {
                dump.summary.files_scanned += 1;
                dump.summary.categories_files += 1;
                let (cats, roots, failed) = decode_categories(&raw, &meta);
                dump.summary.categories_decoded += cats.len();
                dump.summary.categories_failed += failed;
                dump.summary.category_roots.extend(roots);
                dump.categories.extend(cats);
            }
            SCHEMA_MODULAR_SYNTH => {
                dump.summary.files_scanned += 1;
                dump.summary.modular_synth_files += 1;
                let ms = decode_modular_synth(&raw, &meta);
                dump.summary.synth_presets += ms.presets.len();
                dump.summary.synth_assets += ms.assets.len();
                dump.summary.synth_sample_buffers += ms.sample_buffers;
                dump.summary.synth_failed += ms.failed;
                dump.synth_presets.extend(ms.presets);
                dump.synth_assets.extend(ms.assets);
            }
            SCHEMA_DYNAMIC_MIXER => {
                dump.summary.files_scanned += 1;
                dump.summary.dynamic_mixer_files += 1;
                let dm = decode_dynamic_mixer(&raw, &meta);
                dump.summary.mix_patches += dm.patches.len();
                dump.summary.mix_scenes += dm.scenes.len();
                dump.summary.mix_groups += dm.groups.len();
                dump.summary.mix_failed += dm.failed;
                dump.mix_patches.extend(dm.patches);
                dump.mix_scenes.extend(dm.scenes);
                dump.mix_groups.extend(dm.groups);
            }
            SCHEMA_AUDIO_CONFIG => {
                dump.summary.files_scanned += 1;
                dump.summary.audio_config_files += 1;
                let cfg = decode_audio_config(&raw, &meta);
                dump.summary.config_entries += cfg.entries.len();
                dump.summary.config_bank_list_entries += cfg.bank_list_entries;
                dump.summary.config_failed += cfg.failed;
                dump.config_entries.extend(cfg.entries);
            }
            _ => {}
        }
    }
    Ok(dump)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_audiometa(schema: u32, objects: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&audiometa::MAGIC.to_le_bytes());
        let mut index = Vec::new();
        for (h, body) in objects {
            let off = data.len() as u32;
            data.extend_from_slice(body);
            index.push((*h, off));
        }
        let mut out = Vec::new();
        out.extend_from_slice(&schema.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        // Two empty pre-index tables: len=4, count=0
        for _ in 0..2 {
            out.extend_from_slice(&4u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        out.extend_from_slice(&(index.len() as u32).to_le_bytes());
        for (h, off) in index {
            out.extend_from_slice(&h.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
        }
        out
    }

    #[test]
    fn decodes_and_evaluates_curves_schema25() {
        // Class 4 (PiecewiseLinear: 2 points (0, 0) -> (1, 10))
        let mut c4 = vec![4, 0xaa, 0xaa, 0xaa, 0xaa, 0, 0, 0];
        for v in [0.0f32, 1.0] {
            c4.extend_from_slice(&v.to_le_bytes());
        }
        c4.extend_from_slice(&2u32.to_le_bytes());
        for v in [0.0f32, 0.0, 1.0, 10.0] {
            c4.extend_from_slice(&v.to_le_bytes());
        }

        // Class 17 (PiecewiseBezier: 2 points (0,0)-(1,1) with control (0.5, 1.0))
        let mut c17 = vec![17, 0xaa, 0xaa, 0xaa, 0xaa, 0, 0, 0];
        for v in [0.0f32, 1.0] {
            c17.extend_from_slice(&v.to_le_bytes());
        }
        c17.extend_from_slice(&2u32.to_le_bytes());
        for v in [0.0f32, 0.0, 1.0, 1.0] {
            c17.extend_from_slice(&v.to_le_bytes());
        }
        c17.extend_from_slice(&1u32.to_le_bytes());
        for v in [0.5f32, 1.0] {
            c17.extend_from_slice(&v.to_le_bytes());
        }

        let file = pack_audiometa(SCHEMA_CURVES, &[(0x1111_0001, c4), (0x1111_0002, c17)]);
        let meta = audiometa::parse(&file).unwrap();
        let (curves, failed) = decode_curves(&file, &meta);
        assert_eq!(failed, 0);
        assert_eq!(curves.len(), 2);
        assert!((curves[0].eval(0.5).unwrap() - 5.0).abs() < 1e-5);
        // Quadratic bezier at t=0.5: 0.25*0 + 0.5*1.0 + 0.25*1.0 = 0.75
        assert!((curves[1].eval(0.5).unwrap() - 0.75).abs() < 1e-5);
    }

    #[test]
    fn decodes_categories_synth_mixer_and_config() {
        // 1. Categories (schema 41): root -> child
        let mut root_cat = vec![0u8; 82];
        root_cat[1..5].copy_from_slice(&[0xaa; 4]);
        root_cat[8..10].copy_from_slice(&(-700i16).to_le_bytes());
        root_cat[12..14].copy_from_slice(&23900u16.to_le_bytes());
        root_cat[77] = 1;
        root_cat[78..82].copy_from_slice(&0x2222_0002u32.to_le_bytes());
        let mut child_cat = vec![0u8; 78];
        child_cat[1..5].copy_from_slice(&[0xaa; 4]);
        let cat_file = pack_audiometa(SCHEMA_CATEGORIES, &[(0x2222_0001, root_cat), (0x2222_0002, child_cat)]);
        let cat_meta = audiometa::parse(&cat_file).unwrap();
        let (cats, roots, failed) = decode_categories(&cat_file, &cat_meta);
        assert_eq!(failed, 0);
        assert_eq!(roots, vec!["22220001"]);
        assert_eq!(cats[0].volume_mb, -700);
        assert_eq!(cats[0].lpf_hz, 23900);
        assert_eq!(cats[1].parent.as_deref(), Some("22220001"));

        // 2. ModularSynth (schema 20): cls=1 preset + cls=3 asset
        let mut preset = vec![1, 0xaa, 0xaa, 0xaa, 0xaa, 1];
        preset.extend_from_slice(&0xaaaa_1111u32.to_le_bytes());
        preset.extend_from_slice(&440.0f32.to_le_bytes());
        preset.extend_from_slice(&0.0f32.to_le_bytes());
        preset.extend_from_slice(&[0, 0]);
        let mut asset = vec![3, 0xaa, 0xaa, 0xaa, 0xaa];
        asset.extend_from_slice(&1u32.to_le_bytes()); // outputs
        asset.extend_from_slice(&0u32.to_le_bytes()); // inputs
        asset.extend_from_slice(&1u32.to_le_bytes()); // buffers
        asset.extend_from_slice(&[0, 0, 0, 0]);
        asset.extend_from_slice(&4u32.to_le_bytes()); // program_bytes
        asset.extend_from_slice(&0u32.to_le_bytes()); // state_blocks
        asset.extend_from_slice(&[0u8; 8]);
        asset.extend_from_slice(&[0xff, 0xff, 0x00, 0x00]); // HALT
        asset.extend_from_slice(&1u32.to_le_bytes()); // 1 const
        asset.extend_from_slice(&(-1.0f32).to_le_bytes());
        asset.extend_from_slice(&1u32.to_le_bytes()); // 1 var
        asset.extend_from_slice(&0xbbbb_2222u32.to_le_bytes());
        asset.extend_from_slice(&1000.0f32.to_le_bytes());
        let ms_file = pack_audiometa(SCHEMA_MODULAR_SYNTH, &[(0x3333_0001, preset), (0x3333_0002, asset)]);
        let ms_meta = audiometa::parse(&ms_file).unwrap();
        let ms = decode_modular_synth(&ms_file, &ms_meta);
        assert_eq!(ms.failed, 0);
        assert_eq!(ms.presets.len(), 1);
        assert!((ms.presets[0].variables[0].value - 440.0).abs() < 1e-5);
        assert_eq!(ms.assets.len(), 1);
        assert_eq!(ms.assets[0].constants, vec![-1.0]);
        assert_eq!(ms.assets[0].variables[0].hash, "bbbb2222");

        // 3. DynamicMixer (schema 61): MixPatch (1) + MixScene (3) + MixGroup (13)
        let mut mp = vec![0u8; 128];
        mp[0] = 1;
        mp[1..5].copy_from_slice(&[0xaa; 4]);
        mp[5..7].copy_from_slice(&300u16.to_le_bytes());
        mp[7..9].copy_from_slice(&1200u16.to_le_bytes());
        mp[70] = 1; // 1 category
        mp[71..75].copy_from_slice(&0x2222_0002u32.to_le_bytes());
        mp[75..77].copy_from_slice(&(-600i16).to_le_bytes());
        mp[99] = 1; // 1 submix
        mp[100..104].copy_from_slice(&7u32.to_le_bytes());
        let mut scene = vec![3, 1, 0, 0, 0xaa];
        scene.extend_from_slice(&0u32.to_le_bytes());
        scene.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        scene.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        scene.push(0); // pad
        scene.push(1); // 1 primary patch
        scene.extend_from_slice(&5u32.to_le_bytes());
        scene.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        scene.extend_from_slice(&0xe4df_46d5u32.to_le_bytes());
        scene.push(1); // 1 group ref
        scene.extend_from_slice(&0x3au32.to_le_bytes());
        scene.push(0); // 0 secondary patches
        let mut grp = vec![13, 0xaa, 0xaa, 0xaa, 0xaa];
        grp.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        grp.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        grp.extend_from_slice(&1u32.to_le_bytes());
        grp.extend_from_slice(&0xcccc_0001u32.to_le_bytes());
        grp.extend_from_slice(&0xcccc_0002u32.to_le_bytes());
        let dm_file = pack_audiometa(SCHEMA_DYNAMIC_MIXER, &[(0x4444_0001, mp), (0x4444_0002, scene), (0x4444_0003, grp)]);
        let dm_meta = audiometa::parse(&dm_file).unwrap();
        let dm = decode_dynamic_mixer(&dm_file, &dm_meta);
        assert_eq!(dm.failed, 0);
        assert_eq!(dm.patches[0].categories[0].volume_mb, -600);
        assert_eq!(dm.patches[0].submixes[0].target, "7");
        assert_eq!(dm.scenes[0].primary_patches[0].patch_index, 5);
        assert_eq!(dm.scenes[0].group_refs, vec![0x3a]);
        assert_eq!(dm.groups[0].entries.len(), 1);

        // 4. AudioConfig (schema 26): FloatConstant (2) + WeightedTable (26)
        let mut fc = vec![2, 0x10, 0x00, 0x00, 0xaa, 0xaa, 0xaa, 0xaa];
        fc.extend_from_slice(&0.25f32.to_le_bytes());
        let mut wt = vec![26, 0x20, 0x00, 0x00, 0xaa, 0xaa, 0xaa, 0xaa];
        wt.extend_from_slice(&1u32.to_le_bytes());
        wt.extend_from_slice(&0xdddd_0001u32.to_le_bytes());
        wt.extend_from_slice(&0.75f32.to_le_bytes());
        let cfg_file = pack_audiometa(SCHEMA_AUDIO_CONFIG, &[(0x5555_0001, fc), (0x5555_0002, wt)]);
        let cfg_meta = audiometa::parse(&cfg_file).unwrap();
        let cfg = decode_audio_config(&cfg_file, &cfg_meta);
        assert_eq!(cfg.failed, 0);
        assert_eq!(cfg.entries.len(), 2);
    }
}
