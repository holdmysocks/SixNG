//! World `WaterData` (`0xd61c731e`) water-quad PSO decoder and structured
//! ocean / shoreline wave simulation configuration decoder (`sixng water-quads`).
//!
//! Combines two retail water datasets not previously decoded structurally:
//!
//! 1. **`WaterData` (`0xd61c731e`, `levels.rpf` PSO)** — the binary PSO
//!    successor to GTA V's `water.xml`:
//!    ```text
//!    WaterData (0xd61c731e, 256 B):
//!      +0x08  0xed162196 (212 B)  Global water parameters + 12x 0xade9def0
//!      +0xE0  WaterQuads (0x9566f8d5): array<WaterQuad (0x73c700a6, 44 B)>
//!      +0xF0  0xd6acb936: secondary array
//!
//!    WaterQuad (0x73c700a6, 44 B):
//!      +0x00  minX (0x245d6d2b): i16   (RAGE world metres)
//!      +0x02  minY (0xf4058c7c): i16
//!      +0x04  maxX (0xb76ec073): i16
//!      +0x06  maxY (0xca3465fe): i16
//!      +0x08  a1..a4 (0xd3ca3a2e, 0xa2b55809, 0xa98465a7, 0x2d306cf9): u8[4]
//!      +0x0C  raw_u8_hi: u8[4]
//!      +0x10  raw_f10: f32
//!      +0x14  offset (0xa13c79ef): f32
//!      +0x18  z (0xb6606c9e): f32      (water surface elevation, metres)
//!      +0x1C  Type (0xef3665c9): u8    (0=rect, 1=tri_sw, 2=tri_nw, 3=tri_ne, 4=tri_se)
//!      +0x1D  raw_flags: u8[4]
//!      +0x22  raw_u16_a: u16
//!      +0x24  raw_u16_b: u16
//!      +0x26  raw_b26: bool
//!      +0x28  IsInvisible (0xe6957fd9): bool
//!      +0x29  HasLimitedDepth (0xddfcbb06): bool
//!      +0x2A  NoStencil (0x158bcb33): bool
//!    ```
//!    Right-triangle winding (`Type` 1..=4) is verified against retail same-Z
//!    adjacent quad edge contacts (>95% signal on all four types).
//!
//! 2. **Structured `common.rpf` Ocean & Shoreline Wave Simulation XMLs**:
//!    - `OceanSimPresets` (named ocean/bay/lake/river/swamp/puddle wave presets,
//!      3 octave curves each, world preview location/direction, RGBA wavefront
//!      shape curves)
//!    - `OceanWaveCalmingCurves` (6 depth/distance wave-calming curves)
//!    - `PatchConstants` (breaking-wave animation profiles, shore-type Beaufort
//!      foam/spacing rules, and surf spray/mist VFX emitters)
//!    - `ShoreWavePlacementData` (434 coastal breaking-wave spline patches and
//!      7,839 world-space control points with propagation direction, run-up
//!      `maxDistance`, `lateralCoord`, and `amplitude`)
//!    - `EnvironmentalWaterDisturbManager` (environmental disturbers list)

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::gltf::{Material, NodeGroup, TriPrim};
use crate::meta7a::StructDef;
use crate::pso::{self, EnumDef};
use crate::scan::Entry;
use crate::timecycle::{self, Node};
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

pub const WATER_DATA_STRUCT: u32 = 0xd61c_731e;
pub const WATER_QUAD_STRUCT: u32 = 0x73c7_00a6;
pub const GLOBAL_PARAMS_STRUCT: u32 = 0xed16_2196;
pub const GLOBAL_SLOT_STRUCT: u32 = 0xade9_def0;
pub const GLOBAL_ENUM: u32 = 0xb582_6767;

// WaterData member hashes (case-sensitive joaat)
const F_GLOBAL_PARAMS: u32 = 0x671c_311c;
const F_WATER_QUADS: u32 = 0x9566_f8d5;
const F_SECONDARY_QUADS: u32 = 0xd6ac_b936;

// WaterQuad member hashes
const F_MIN_X: u32 = 0x245d_6d2b;
const F_MIN_Y: u32 = 0xf405_8c7c;
const F_MAX_X: u32 = 0xb76e_c073;
const F_MAX_Y: u32 = 0xca34_65fe;
const F_A1: u32 = 0xd3ca_3a2e;
const F_A2: u32 = 0xa2b5_5809;
const F_A3: u32 = 0xa984_65a7;
const F_A4: u32 = 0x2d30_6cf9;
const F_RAW_F10: u32 = 0x4774_735c;
const F_OFFSET: u32 = 0xa13c_79ef;
const F_Z: u32 = 0xb660_6c9e;
const F_TYPE: u32 = 0xef36_65c9;
const F_RAW_U16_A: u32 = 0xd79f_f410;
const F_RAW_U16_B: u32 = 0x8c04_76cc;
const F_RAW_B26: u32 = 0x6f8b_8deb;
const F_IS_INVISIBLE: u32 = 0xe695_7fd9;
const F_HAS_LIMITED_DEPTH: u32 = 0xddfc_bb06;
const F_NO_STENCIL: u32 = 0x158b_cb33;

/// Default retail ocean surface height (`0.300 m`) when no quads are present.
pub const DEFAULT_SEA_LEVEL_M: f32 = 0.3;

// ============================================================================
// WaterData (`0xd61c731e`) PSO structs
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct WaterGlobalSlot {
    pub index: usize,
    pub enum_value: u32,
    pub param_a: f32,
    pub param_b: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaterGlobalParams {
    pub header_floats: [f32; 4],
    pub slots: Vec<WaterGlobalSlot>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaterQuad {
    pub index: usize,
    pub min_x: i16,
    pub min_y: i16,
    pub max_x: i16,
    pub max_y: i16,
    pub z: f32,
    pub offset: f32,
    /// `0` = full rectangle, `1` = SW right triangle, `2` = NW right triangle,
    /// `3` = NE right triangle, `4` = SE right triangle.
    pub quad_type: u8,
    pub shape: &'static str,
    pub alphas: [u8; 4],
    pub is_invisible: bool,
    pub has_limited_depth: bool,
    pub no_stencil: bool,
    pub area_m2: f64,
    pub raw_u8_hi: [u8; 4],
    pub raw_f10: f32,
    pub raw_flags: [u8; 4],
    pub raw_u16: [u16; 2],
    pub raw_b26: bool,
}

impl WaterQuad {
    pub fn shape_name(quad_type: u8) -> &'static str {
        match quad_type {
            0 => "rect",
            1 => "tri_sw",
            2 => "tri_nw",
            3 => "tri_ne",
            4 => "tri_se",
            _ => "unknown",
        }
    }

    /// CCW 2D polygon vertices in RAGE world space `(x, y)` metres.
    ///
    /// Edge-contact verification across all 1,160 retail triangular quads:
    /// - `Type 1` (`tri_sw`): right-angle legs along `S (y=minY)` and `W (x=minX)`
    /// - `Type 2` (`tri_nw`): right-angle legs along `W (x=minX)` and `N (y=maxY)`
    /// - `Type 3` (`tri_ne`): right-angle legs along `N (y=maxY)` and `E (x=maxX)`
    /// - `Type 4` (`tri_se`): right-angle legs along `S (y=minY)` and `E (x=maxX)`
    pub fn polygon_2d(&self) -> Vec<[f32; 2]> {
        let (x0, y0, x1, y1) = (self.min_x as f32, self.min_y as f32, self.max_x as f32, self.max_y as f32);
        match self.quad_type {
            1 => vec![[x0, y0], [x1, y0], [x0, y1]],
            2 => vec![[x0, y0], [x1, y1], [x0, y1]],
            3 => vec![[x1, y0], [x1, y1], [x0, y1]],
            4 => vec![[x0, y0], [x1, y0], [x1, y1]],
            _ => vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
        }
    }

    pub fn compute_area_m2(min_x: i16, min_y: i16, max_x: i16, max_y: i16, quad_type: u8) -> f64 {
        let w = (max_x as f64 - min_x as f64).max(0.0);
        let h = (max_y as f64 - min_y as f64).max(0.0);
        let full = w * h;
        if (1..=4).contains(&quad_type) {
            full * 0.5
        } else {
            full
        }
    }

    pub fn body_class(&self, sea_level_m: f32) -> &'static str {
        if (self.z - sea_level_m).abs() < 0.05 {
            "ocean_or_sea_level"
        } else if self.z < sea_level_m - 0.05 {
            "below_sea_level"
        } else {
            "inland_elevated"
        }
    }

    pub fn overlaps_bbox(&self, bbox: [f32; 4]) -> bool {
        (self.max_x as f32) >= bbox[0]
            && (self.min_x as f32) <= bbox[2]
            && (self.max_y as f32) >= bbox[1]
            && (self.min_y as f32) <= bbox[3]
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WaterDataFile {
    pub entry_id: String,
    pub global_params: Option<WaterGlobalParams>,
    pub quads: Vec<WaterQuad>,
    pub secondary_count: usize,
    pub sea_level_m: f32,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub enums: BTreeMap<String, Vec<(i64, String)>>,
}

// ============================================================================
// Structured `common.rpf` Ocean / Shoreline Simulation Configs
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct OceanSimPreset {
    pub name: String,
    pub id: f32,
    pub location: [f32; 3],
    pub direction: [f32; 3],
    pub octaves: Vec<Vec<[f32; 2]>>,
}

impl OceanSimPreset {
    /// Piecewise-linear evaluation of octave curve `octave` at `t` (clamped).
    pub fn eval_octave(&self, octave: usize, t: f32) -> Option<f32> {
        let pts = self.octaves.get(octave)?;
        eval_curve_2d(pts, t)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OceanSimPresetsData {
    pub source: String,
    pub presets: Vec<OceanSimPreset>,
    pub wavefront_shapes: BTreeMap<String, Vec<[f32; 2]>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OceanCalmingCurvesData {
    pub source: String,
    pub curves: Vec<Vec<[f32; 2]>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaveBreakPoint {
    pub relative_position: f32,
    pub height: f32,
    pub intensity: f32,
    pub velocity: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaveBreakProfile {
    pub name: String,
    pub patch_size: f32,
    pub break_frame: f32,
    pub curl_frame: f32,
    pub crash_frame: f32,
    pub wash_frame: f32,
    pub backwash_frame: f32,
    pub break_points: Vec<WaveBreakPoint>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShoreTypeConfig {
    pub index: usize,
    pub min_distance_between_waves: f32,
    pub max_distance_between_waves: f32,
    pub supported_profiles_mask: u32,
    pub supported_profile_names: Vec<String>,
    pub persistent_foam_min_beaufort: f32,
    pub persistent_foam_max_beaufort: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShoreWaveVfx {
    pub name: String,
    pub state_mask: u32,
    pub state_name: &'static str,
    pub emission_rate: f32,
    pub state_fuzziness: f32,
    pub direction: f32,
    pub direction_variance: f32,
    pub height: f32,
    pub velocity: f32,
    pub velocity_variance: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PatchConstantsData {
    pub source: String,
    pub scale_offset: [f32; 4],
    pub period_in_seconds: f32,
    pub no_wash_distance_offset: f32,
    pub particle_density: f32,
    pub particle_threshold: f32,
    pub particle_max_distance: f32,
    pub profiles: Vec<WaveBreakProfile>,
    pub shore_types: Vec<ShoreTypeConfig>,
    pub visual_effects: Vec<ShoreWaveVfx>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShoreWavePoint {
    pub position: [f32; 2],
    pub direction: [f32; 2],
    pub lateral_coord: f32,
    pub max_distance: f32,
    pub amplitude: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShoreWavePatch {
    pub index: usize,
    pub is_loop: bool,
    pub wave_type: u32,
    pub length_m: f32,
    pub mean_max_distance_m: f32,
    pub mean_amplitude: f32,
    pub control_points: Vec<ShoreWavePoint>,
}

impl ShoreWavePatch {
    pub fn overlaps_bbox(&self, bbox: [f32; 4]) -> bool {
        self.control_points.iter().any(|p| {
            p.position[0] >= bbox[0]
                && p.position[0] <= bbox[2]
                && p.position[1] >= bbox[1]
                && p.position[1] <= bbox[3]
        })
    }

    /// Swept wave run-up polygon formed by joining the start curve (`position`)
    /// with the reversed far curve (`position + direction * max_distance`).
    pub fn runup_polygon_2d(&self) -> Option<Vec<[f32; 2]>> {
        if self.control_points.len() < 2 {
            return None;
        }
        let mut ring = Vec::with_capacity(self.control_points.len() * 2 + 1);
        for cp in &self.control_points {
            ring.push(cp.position);
        }
        for cp in self.control_points.iter().rev() {
            let len = (cp.direction[0] * cp.direction[0] + cp.direction[1] * cp.direction[1]).sqrt();
            let (dx, dy) = if len > 1e-6 { (cp.direction[0] / len, cp.direction[1] / len) } else { (0.0, 0.0) };
            ring.push([cp.position[0] + dx * cp.max_distance, cp.position[1] + dy * cp.max_distance]);
        }
        if let Some(&first) = ring.first() {
            ring.push(first);
        }
        Some(ring)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ShoreWavePlacementDataSet {
    pub source: String,
    pub patches: Vec<ShoreWavePatch>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaterDisturbManagerData {
    pub source: String,
    pub disturbers: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct WaterSimConfigs {
    pub ocean_sim_presets: Option<OceanSimPresetsData>,
    pub ocean_wave_calming_curves: Option<OceanCalmingCurvesData>,
    pub patch_constants: Option<PatchConstantsData>,
    pub shore_wave_placement: Option<ShoreWavePlacementDataSet>,
    pub disturb_manager: Option<WaterDisturbManagerData>,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub bbox: Option<[f32; 4]>,
    pub sea_only: bool,
    pub inland_only: bool,
}

#[derive(Debug, Clone)]
pub struct Dataset {
    pub water_files: Vec<WaterDataFile>,
    pub sim: WaterSimConfigs,
}

// ============================================================================
// Helpers
// ============================================================================

pub fn eval_curve_2d(pts: &[[f32; 2]], t: f32) -> Option<f32> {
    if pts.is_empty() {
        return None;
    }
    if pts.len() == 1 || t <= pts[0][0] {
        return Some(pts[0][1]);
    }
    if t >= pts[pts.len() - 1][0] {
        return Some(pts[pts.len() - 1][1]);
    }
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if t >= a[0] && t <= b[0] {
            let span = b[0] - a[0];
            if span.abs() < 1e-9 {
                return Some(a[1]);
            }
            let u = (t - a[0]) / span;
            return Some(a[1] + (b[1] - a[1]) * u);
        }
    }
    Some(pts[pts.len() - 1][1])
}

fn member_off(sd: Option<&StructDef>, hash: u32, fallback: usize) -> usize {
    sd.and_then(|s| s.members.iter().find(|m| m.hash == hash).map(|m| m.off as usize))
        .unwrap_or(fallback)
}

fn format_enums(enums: &HashMap<u32, EnumDef>) -> BTreeMap<String, Vec<(i64, String)>> {
    let mut out = BTreeMap::new();
    for (&h, ed) in enums {
        let vals = ed
            .values
            .iter()
            .map(|v| (v.value, format!("{:08x}", v.name_hash)))
            .collect();
        out.insert(format!("{h:08x}"), vals);
    }
    out
}

fn dominant_sea_level(quads: &[WaterQuad]) -> f32 {
    let mut hist: HashMap<i32, usize> = HashMap::new();
    for q in quads {
        if q.z.is_finite() {
            *hist.entry((q.z * 100.0).round() as i32).or_default() += 1;
        }
    }
    hist.into_iter()
        .max_by_key(|&(_, c)| c)
        .map(|(k, _)| k as f32 / 100.0)
        .unwrap_or(DEFAULT_SEA_LEVEL_M)
}

// ============================================================================
// PSO Parsing (`WaterData` 0xd61c731e)
// ============================================================================

/// Parse a single `WaterData` (`0xd61c731e`) PSO byte buffer.
/// Returns `None` if the buffer is not a `WaterData` PSO.
pub fn parse_water_data_pso(entry_id: &str, data: &[u8]) -> Option<WaterDataFile> {
    let pso = pso::parse(data)?;
    if !pso.structs.contains_key(&WATER_DATA_STRUCT) {
        return None;
    }
    let meta = pso.meta();
    let r = meta.r;
    let root_sd = pso.structs.get(&WATER_DATA_STRUCT);
    let quad_sd = pso.structs.get(&WATER_QUAD_STRUCT);

    let off_global = member_off(root_sd, F_GLOBAL_PARAMS, 0x08);
    let off_quads = member_off(root_sd, F_WATER_QUADS, 0xE0);
    let off_sec = member_off(root_sd, F_SECONDARY_QUADS, 0xF0);

    let mut global_params = None;
    let mut secondary_count = 0usize;
    let mut quads = Vec::new();

    let off_min_x = member_off(quad_sd, F_MIN_X, 0x00);
    let off_min_y = member_off(quad_sd, F_MIN_Y, 0x02);
    let off_max_x = member_off(quad_sd, F_MAX_X, 0x04);
    let off_max_y = member_off(quad_sd, F_MAX_Y, 0x06);
    let off_a1 = member_off(quad_sd, F_A1, 0x08);
    let off_a2 = member_off(quad_sd, F_A2, 0x09);
    let off_a3 = member_off(quad_sd, F_A3, 0x0A);
    let off_a4 = member_off(quad_sd, F_A4, 0x0B);
    let off_f10 = member_off(quad_sd, F_RAW_F10, 0x10);
    let off_offset = member_off(quad_sd, F_OFFSET, 0x14);
    let off_z = member_off(quad_sd, F_Z, 0x18);
    let off_type = member_off(quad_sd, F_TYPE, 0x1C);
    let off_u16_a = member_off(quad_sd, F_RAW_U16_A, 0x22);
    let off_u16_b = member_off(quad_sd, F_RAW_U16_B, 0x24);
    let off_b26 = member_off(quad_sd, F_RAW_B26, 0x26);
    let off_invis = member_off(quad_sd, F_IS_INVISIBLE, 0x28);
    let off_lim = member_off(quad_sd, F_HAS_LIMITED_DEPTH, 0x29);
    let off_nosten = member_off(quad_sd, F_NO_STENCIL, 0x2A);

    let quad_sz = quad_sd.map(|s| s.size as usize).unwrap_or(44).max(44);

    let decode_quad = |index: usize, o: usize| -> Option<WaterQuad> {
        if o + quad_sz > r.sys.len() {
            return None;
        }
        let min_x = r.u16(o + off_min_x) as i16;
        let min_y = r.u16(o + off_min_y) as i16;
        let max_x = r.u16(o + off_max_x) as i16;
        let max_y = r.u16(o + off_max_y) as i16;
        let alphas = [
            r.sys[o + off_a1],
            r.sys[o + off_a2],
            r.sys[o + off_a3],
            r.sys[o + off_a4],
        ];
        let raw_u8_hi = [
            r.sys.get(o + 0x0C).copied().unwrap_or(0),
            r.sys.get(o + 0x0D).copied().unwrap_or(0),
            r.sys.get(o + 0x0E).copied().unwrap_or(0),
            r.sys.get(o + 0x0F).copied().unwrap_or(0),
        ];
        let raw_f10 = r.f32(o + off_f10);
        let offset = r.f32(o + off_offset);
        let z = r.f32(o + off_z);
        let quad_type = r.sys[o + off_type];
        let raw_flags = [
            r.sys.get(o + 0x1D).copied().unwrap_or(0),
            r.sys.get(o + 0x1E).copied().unwrap_or(0),
            r.sys.get(o + 0x1F).copied().unwrap_or(0),
            r.sys.get(o + 0x20).copied().unwrap_or(0),
        ];
        let raw_u16 = [r.u16(o + off_u16_a), r.u16(o + off_u16_b)];
        let raw_b26 = r.sys.get(o + off_b26).copied().unwrap_or(0) != 0;
        let is_invisible = r.sys.get(o + off_invis).copied().unwrap_or(0) != 0;
        let has_limited_depth = r.sys.get(o + off_lim).copied().unwrap_or(0) != 0;
        let no_stencil = r.sys.get(o + off_nosten).copied().unwrap_or(0) != 0;
        let area_m2 = WaterQuad::compute_area_m2(min_x, min_y, max_x, max_y, quad_type);

        Some(WaterQuad {
            index,
            min_x,
            min_y,
            max_x,
            max_y,
            z,
            offset,
            quad_type,
            shape: WaterQuad::shape_name(quad_type),
            alphas,
            is_invisible,
            has_limited_depth,
            no_stencil,
            area_m2,
            raw_u8_hi,
            raw_f10,
            raw_flags,
            raw_u16,
            raw_b26,
        })
    };

    if let Some(&root_off) = meta.objects(WATER_DATA_STRUCT).first() {
        let gp_off = root_off + off_global;
        if gp_off + 208 <= r.sys.len() {
            let header_floats = [
                r.f32(gp_off),
                r.f32(gp_off + 4),
                r.f32(gp_off + 8),
                r.f32(gp_off + 12),
            ];
            let mut slots = Vec::with_capacity(12);
            for i in 0..12 {
                let sp = gp_off + 16 + i * 16;
                slots.push(WaterGlobalSlot {
                    index: i,
                    enum_value: r.u32(sp),
                    param_a: r.f32(sp + 4),
                    param_b: r.f32(sp + 8),
                    height: r.f32(sp + 12),
                });
            }
            global_params = Some(WaterGlobalParams { header_floats, slots });
        }

        if root_off + off_sec + 10 <= r.sys.len() {
            secondary_count = r.u16(root_off + off_sec + 8) as usize;
        }

        if root_off + off_quads + 10 <= r.sys.len() {
            let cnt = r.u16(root_off + off_quads + 8) as usize;
            if cnt > 0 {
                if let Some((_, base)) = meta.ptr(r.u64(root_off + off_quads)) {
                    quads.reserve(cnt);
                    for i in 0..cnt {
                        if let Some(q) = decode_quad(i, base + i * quad_sz) {
                            quads.push(q);
                        }
                    }
                }
            }
        }
    }

    // Fallback: iterate block objects directly if root pointer didn't resolve.
    if quads.is_empty() {
        for (i, o) in meta.objects(WATER_QUAD_STRUCT).into_iter().enumerate() {
            if let Some(q) = decode_quad(i, o) {
                quads.push(q);
            }
        }
    }

    let sea_level_m = dominant_sea_level(&quads);
    Some(WaterDataFile {
        entry_id: entry_id.to_string(),
        global_params,
        quads,
        secondary_count,
        sea_level_m,
        enums: format_enums(&pso.enums),
    })
}

/// Scan all `Kind::Pso` entries in `archive` (typically `levels.rpf`) for
/// `WaterData` (`0xd61c731e`) PSO files.
pub fn scan_water_data(archive: &ArchiveInfo, entries: &[&Entry]) -> Vec<WaterDataFile> {
    let psos: Vec<&Entry> = entries.iter().copied().filter(|e| e.kind == Kind::Pso).collect();
    let mut files: Vec<WaterDataFile> = psos
        .par_iter()
        .filter_map(|e| {
            let data = crate::scan::read_entry(&archive.path, e).ok()?;
            parse_water_data_pso(&e.id, &data)
        })
        .collect();
    files.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    files
}

// ============================================================================
// Structured XML Parsers (`common.rpf`)
// ============================================================================

fn child_text<'a>(n: &'a Node, tag: &str) -> &'a str {
    n.child(tag).map(|c| c.text.trim()).unwrap_or("")
}

fn child_f32(n: &Node, tag: &str) -> f32 {
    n.child(tag)
        .and_then(|c| c.attr("value").or(Some(c.text.trim())))
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(0.0)
}

fn child_u32(n: &Node, tag: &str) -> u32 {
    n.child(tag)
        .and_then(|c| c.attr("value").or(Some(c.text.trim())))
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0)
}

fn child_bool(n: &Node, tag: &str) -> bool {
    n.child(tag)
        .and_then(|c| c.attr("value").or(Some(c.text.trim())))
        .is_some_and(|s| s.eq_ignore_ascii_case("true") || s == "1")
}

fn child_vec2(n: &Node, tag: &str) -> [f32; 2] {
    let Some(c) = n.child(tag) else { return [0.0; 2] };
    [
        c.attr("x").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("y").and_then(|s| s.parse().ok()).unwrap_or(0.0),
    ]
}

fn child_vec3(n: &Node, tag: &str) -> [f32; 3] {
    let Some(c) = n.child(tag) else { return [0.0; 3] };
    [
        c.attr("x").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("y").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("z").and_then(|s| s.parse().ok()).unwrap_or(0.0),
    ]
}

fn child_vec4(n: &Node, tag: &str) -> [f32; 4] {
    let Some(c) = n.child(tag) else { return [0.0; 4] };
    [
        c.attr("x").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("y").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("z").and_then(|s| s.parse().ok()).unwrap_or(0.0),
        c.attr("w").and_then(|s| s.parse().ok()).unwrap_or(0.0),
    ]
}

fn parse_vec2_array(text: &str) -> Vec<[f32; 2]> {
    let nums: Vec<f32> = text
        .split_whitespace()
        .filter_map(|t| t.parse::<f32>().ok())
        .collect();
    nums.chunks_exact(2).map(|c| [c[0], c[1]]).collect()
}

fn parse_ocean_sim_presets(source: &str, root: &Node) -> OceanSimPresetsData {
    let mut presets = Vec::new();
    if let Some(list) = root.child("Presets") {
        for item in list.children.iter().filter(|c| c.name.eq_ignore_ascii_case("Item")) {
            let mut octaves = Vec::new();
            if let Some(octs) = item.child("Octaves") {
                for oi in octs.children.iter().filter(|c| c.name.eq_ignore_ascii_case("Item")) {
                    if let Some(cp) = oi.child("ControlPoints") {
                        octaves.push(parse_vec2_array(&cp.text));
                    }
                }
            }
            presets.push(OceanSimPreset {
                name: child_text(item, "Name").to_string(),
                id: child_f32(item, "Id"),
                location: child_vec3(item, "Location"),
                direction: child_vec3(item, "Direction"),
                octaves,
            });
        }
    }
    let mut wavefront_shapes = BTreeMap::new();
    for (tag, key) in [
        ("WavefrontShapeR", "R"),
        ("WavefrontShapeG", "G"),
        ("WavefrontShapeB", "B"),
        ("WavefrontShapeA", "A"),
    ] {
        if let Some(node) = root.child(tag) {
            if let Some(cp) = node
                .children
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case("Item"))
                .and_then(|it| it.child("ControlPoints"))
                .or_else(|| node.child("ControlPoints"))
            {
                wavefront_shapes.insert(key.to_string(), parse_vec2_array(&cp.text));
            }
        }
    }
    OceanSimPresetsData {
        source: source.to_string(),
        presets,
        wavefront_shapes,
    }
}

fn parse_calming_curves(source: &str, root: &Node) -> OceanCalmingCurvesData {
    let mut curves = Vec::new();
    if let Some(list) = root.child("Curves") {
        for item in list.children.iter().filter(|c| c.name.eq_ignore_ascii_case("Item")) {
            if let Some(cp) = item.child("ControlPoints") {
                curves.push(parse_vec2_array(&cp.text));
            }
        }
    }
    OceanCalmingCurvesData {
        source: source.to_string(),
        curves,
    }
}

fn vfx_state_name(mask: u32) -> &'static str {
    match mask {
        1 => "before_crest",
        2 => "crest",
        4 => "slump",
        8 => "wash",
        _ => "custom",
    }
}

fn parse_patch_constants(source: &str, root: &Node) -> PatchConstantsData {
    let mut profiles = Vec::new();
    if let Some(list) = root.child("Profiles") {
        for item in list.children.iter().filter(|c| c.name.eq_ignore_ascii_case("Item")) {
            let mut break_points = Vec::new();
            if let Some(bps) = item.child("BreakPoint") {
                for bp in bps.children.iter().filter(|c| c.name.eq_ignore_ascii_case("Item")) {
                    break_points.push(WaveBreakPoint {
                        relative_position: child_f32(bp, "RelativePosition"),
                        height: child_f32(bp, "Height"),
                        intensity: child_f32(bp, "Intensity"),
                        velocity: child_f32(bp, "Velocity"),
                    });
                }
            }
            profiles.push(WaveBreakProfile {
                name: child_text(item, "Name").to_string(),
                patch_size: child_f32(item, "PatchSize"),
                break_frame: child_f32(item, "BreakFrame"),
                curl_frame: child_f32(item, "CurlFrame"),
                crash_frame: child_f32(item, "CrashFrame"),
                wash_frame: child_f32(item, "WashFrame"),
                backwash_frame: child_f32(item, "BackwashFrame"),
                break_points,
            });
        }
    }

    let mut shore_types = Vec::new();
    if let Some(list) = root.child("ShoreTypes") {
        for (index, item) in list
            .children
            .iter()
            .filter(|c| c.name.eq_ignore_ascii_case("Item"))
            .enumerate()
        {
            let mask = child_u32(item, "SupportedProfiles");
            let supported_profile_names = profiles
                .iter()
                .enumerate()
                .filter(|(i, _)| (mask & (1u32 << i)) != 0)
                .map(|(_, p)| p.name.clone())
                .collect();
            shore_types.push(ShoreTypeConfig {
                index,
                min_distance_between_waves: child_f32(item, "MinDistanceBetweenWaves"),
                max_distance_between_waves: child_f32(item, "MaxDistanceBetweenWaves"),
                supported_profiles_mask: mask,
                supported_profile_names,
                persistent_foam_min_beaufort: child_f32(item, "PersistentFoamMinBeaufort"),
                persistent_foam_max_beaufort: child_f32(item, "PersistentFoamMaxBeaufort"),
            });
        }
    }

    let mut visual_effects = Vec::new();
    if let Some(list) = root.child("VisualEffects") {
        for item in list.children.iter().filter(|c| c.name.eq_ignore_ascii_case("Item")) {
            let state_mask = child_u32(item, "State");
            visual_effects.push(ShoreWaveVfx {
                name: child_text(item, "Name").to_string(),
                state_mask,
                state_name: vfx_state_name(state_mask),
                emission_rate: child_f32(item, "EmissionRate"),
                state_fuzziness: child_f32(item, "StateFuzziness"),
                direction: child_f32(item, "Direction"),
                direction_variance: child_f32(item, "DirectionVariance"),
                height: child_f32(item, "Height"),
                velocity: child_f32(item, "Velocity"),
                velocity_variance: child_f32(item, "VelocityVariance"),
            });
        }
    }

    PatchConstantsData {
        source: source.to_string(),
        scale_offset: child_vec4(root, "ScaleOffset"),
        period_in_seconds: child_f32(root, "PeriodInSeconds"),
        no_wash_distance_offset: child_f32(root, "NoWashDistanceOffset"),
        particle_density: child_f32(root, "ParticleDensity"),
        particle_threshold: child_f32(root, "ParticleThreshold"),
        particle_max_distance: child_f32(root, "ParticleMaxDistance"),
        profiles,
        shore_types,
        visual_effects,
    }
}

fn parse_shore_wave_placement(source: &str, root: &Node) -> ShoreWavePlacementDataSet {
    let mut patches = Vec::new();
    if let Some(list) = root.child("Patches") {
        for (index, item) in list
            .children
            .iter()
            .filter(|c| c.name.eq_ignore_ascii_case("item"))
            .enumerate()
        {
            let is_loop = child_bool(item, "loop");
            let wave_type = child_u32(item, "waveType");
            let mut control_points = Vec::new();
            if let Some(cps) = item.child("ControlPoints") {
                for cp in cps.children.iter().filter(|c| c.name.eq_ignore_ascii_case("item")) {
                    control_points.push(ShoreWavePoint {
                        position: child_vec2(cp, "position"),
                        direction: child_vec2(cp, "direction"),
                        lateral_coord: child_f32(cp, "lateralCoord"),
                        max_distance: child_f32(cp, "maxDistance"),
                        amplitude: child_f32(cp, "amplitude"),
                    });
                }
            }
            let mut length_m = 0.0f32;
            for w in control_points.windows(2) {
                let dx = w[1].position[0] - w[0].position[0];
                let dy = w[1].position[1] - w[0].position[1];
                length_m += (dx * dx + dy * dy).sqrt();
            }
            if is_loop && control_points.len() >= 3 {
                let a = &control_points[control_points.len() - 1];
                let b = &control_points[0];
                let dx = b.position[0] - a.position[0];
                let dy = b.position[1] - a.position[1];
                length_m += (dx * dx + dy * dy).sqrt();
            }
            let n = control_points.len().max(1) as f32;
            let mean_max_distance_m = control_points.iter().map(|c| c.max_distance).sum::<f32>() / n;
            let mean_amplitude = control_points.iter().map(|c| c.amplitude).sum::<f32>() / n;
            patches.push(ShoreWavePatch {
                index,
                is_loop,
                wave_type,
                length_m,
                mean_max_distance_m,
                mean_amplitude,
                control_points,
            });
        }
    }
    ShoreWavePlacementDataSet {
        source: source.to_string(),
        patches,
    }
}

fn node_to_json(n: &Node) -> Value {
    if n.children.is_empty() && n.attrs.is_empty() {
        return json!(n.text.trim());
    }
    let mut obj = serde_json::Map::new();
    for (k, v) in &n.attrs {
        obj.insert(k.clone(), json!(v));
    }
    if !n.text.trim().is_empty() {
        obj.insert("_text".into(), json!(n.text.trim()));
    }
    for ch in &n.children {
        let val = node_to_json(ch);
        if let Some(existing) = obj.get_mut(&ch.name) {
            if let Some(arr) = existing.as_array_mut() {
                arr.push(val);
            } else {
                let prev = existing.take();
                *existing = json!([prev, val]);
            }
        } else {
            obj.insert(ch.name.clone(), val);
        }
    }
    Value::Object(obj)
}

fn parse_disturb_manager(source: &str, root: &Node) -> WaterDisturbManagerData {
    let mut disturbers = Vec::new();
    if let Some(list) = root.child("Disturbers") {
        for item in &list.children {
            disturbers.push(node_to_json(item));
        }
    }
    WaterDisturbManagerData {
        source: source.to_string(),
        disturbers,
    }
}

/// Decode the 5 structured ocean & shoreline wave simulation XML configs from
/// `common.rpf` (handling concatenated multi-XML entries via `parse_xml_all`).
pub fn decode_sim_configs(common_path: &Path, entries: &[&Entry]) -> Result<WaterSimConfigs> {
    let mut cfg = WaterSimConfigs::default();
    for e in entries {
        if e.kind != Kind::Xml {
            continue;
        }
        let Ok(bytes) = crate::scan::read_entry(common_path, e) else { continue };
        let Ok(src) = std::str::from_utf8(&bytes) else { continue };
        if !src.contains("OceanSimPresets")
            && !src.contains("OceanWaveCalmingCurves")
            && !src.contains("PatchConstants")
            && !src.contains("ShoreWavePlacementData")
            && !src.contains("EnvironmentalWaterDisturbManager")
        {
            continue;
        }
        for doc in timecycle::parse_xml_all(src).unwrap_or_default() {
            match doc.name.as_str() {
                "OceanSimPresets" => cfg.ocean_sim_presets = Some(parse_ocean_sim_presets(&e.id, &doc)),
                "OceanWaveCalmingCurves" => cfg.ocean_wave_calming_curves = Some(parse_calming_curves(&e.id, &doc)),
                "PatchConstants" => cfg.patch_constants = Some(parse_patch_constants(&e.id, &doc)),
                "ShoreWavePlacementData" => cfg.shore_wave_placement = Some(parse_shore_wave_placement(&e.id, &doc)),
                "EnvironmentalWaterDisturbManager" => cfg.disturb_manager = Some(parse_disturb_manager(&e.id, &doc)),
                _ => {}
            }
        }
    }
    Ok(cfg)
}

// ============================================================================
// Filtering, Summaries, GeoJSON & GLB Export
// ============================================================================

fn filter_quads<'a>(ds: &'a Dataset, filter: &Filter) -> Vec<(f32, &'a WaterQuad)> {
    let mut out = Vec::new();
    for wf in &ds.water_files {
        for q in &wf.quads {
            if let Some(bb) = filter.bbox {
                if !q.overlaps_bbox(bb) {
                    continue;
                }
            }
            let cls = q.body_class(wf.sea_level_m);
            if filter.sea_only && cls != "ocean_or_sea_level" {
                continue;
            }
            if filter.inland_only && cls == "ocean_or_sea_level" {
                continue;
            }
            out.push((wf.sea_level_m, q));
        }
    }
    out
}

fn filter_patches<'a>(ds: &'a Dataset, filter: &Filter) -> Vec<&'a ShoreWavePatch> {
    let Some(sw) = &ds.sim.shore_wave_placement else {
        return Vec::new();
    };
    sw.patches
        .iter()
        .filter(|p| filter.bbox.map_or(true, |bb| p.overlaps_bbox(bb)))
        .collect()
}

pub fn summarize(levels_id: &str, ds: &Dataset, filter: &Filter) -> Value {
    let quads = filter_quads(ds, filter);
    let patches = filter_patches(ds, filter);

    let mut by_type: BTreeMap<&str, usize> = BTreeMap::new();
    let mut by_class: BTreeMap<&str, usize> = BTreeMap::new();
    let mut area_by_class_km2: BTreeMap<&str, f64> = BTreeMap::new();
    let mut total_area_m2 = 0.0f64;
    let mut x_min = i16::MAX;
    let mut x_max = i16::MIN;
    let mut y_min = i16::MAX;
    let mut y_max = i16::MIN;
    let mut z_min = f32::INFINITY;
    let mut z_max = f32::NEG_INFINITY;
    let mut invisible = 0usize;
    let mut limited_depth = 0usize;
    let mut no_stencil = 0usize;

    for &(sea_level, q) in &quads {
        let cls = q.body_class(sea_level);
        *by_type.entry(q.shape).or_default() += 1;
        *by_class.entry(cls).or_default() += 1;
        *area_by_class_km2.entry(cls).or_default() += q.area_m2 / 1e6;
        total_area_m2 += q.area_m2;
        x_min = x_min.min(q.min_x);
        x_max = x_max.max(q.max_x);
        y_min = y_min.min(q.min_y);
        y_max = y_max.max(q.max_y);
        if q.z.is_finite() {
            z_min = z_min.min(q.z);
            z_max = z_max.max(q.z);
        }
        invisible += usize::from(q.is_invisible);
        limited_depth += usize::from(q.has_limited_depth);
        no_stencil += usize::from(q.no_stencil);
    }

    let area_by_class_rounded: BTreeMap<&str, f64> = area_by_class_km2
        .into_iter()
        .map(|(k, v)| (k, (v * 1000.0).round() / 1000.0))
        .collect();

    let mut wave_types: BTreeMap<u32, usize> = BTreeMap::new();
    let mut total_cp = 0usize;
    let mut total_len_m = 0.0f64;
    for p in &patches {
        *wave_types.entry(p.wave_type).or_default() += 1;
        total_cp += p.control_points.len();
        total_len_m += p.length_m as f64;
    }

    json!({
        "levels_archive": levels_id,
        "water_data_files": ds.water_files.iter().map(|f| json!({
            "entry_id": f.entry_id,
            "quads": f.quads.len(),
            "secondary_count": f.secondary_count,
            "sea_level_m": f.sea_level_m,
        })).collect::<Vec<_>>(),
        "water_quads": {
            "count": quads.len(),
            "total_area_km2": (total_area_m2 / 1e6 * 1000.0).round() / 1000.0,
            "by_shape": by_type,
            "by_class": by_class,
            "area_km2_by_class": area_by_class_rounded,
            "world_bounds_xy": if quads.is_empty() { Value::Null } else { json!({"min": [x_min, y_min], "max": [x_max, y_max]}) },
            "z_range_m": if z_min.is_finite() { json!([z_min, z_max]) } else { Value::Null },
            "flags": {"invisible": invisible, "limited_depth": limited_depth, "no_stencil": no_stencil},
        },
        "ocean_sim_presets": ds.sim.ocean_sim_presets.as_ref().map(|p| json!({
            "source": p.source,
            "presets": p.presets.len(),
            "preset_names": p.presets.iter().map(|x| &x.name).collect::<Vec<_>>(),
            "wavefront_shapes": p.wavefront_shapes.keys().collect::<Vec<_>>(),
        })),
        "ocean_wave_calming_curves": ds.sim.ocean_wave_calming_curves.as_ref().map(|c| json!({
            "source": c.source,
            "curves": c.curves.len(),
        })),
        "patch_constants": ds.sim.patch_constants.as_ref().map(|p| json!({
            "source": p.source,
            "profiles": p.profiles.iter().map(|x| &x.name).collect::<Vec<_>>(),
            "shore_types": p.shore_types.len(),
            "visual_effects": p.visual_effects.iter().map(|x| &x.name).collect::<Vec<_>>(),
            "period_in_seconds": p.period_in_seconds,
        })),
        "shore_waves": {
            "source": ds.sim.shore_wave_placement.as_ref().map(|s| s.source.as_str()),
            "patches": patches.len(),
            "control_points": total_cp,
            "total_shoreline_km": (total_len_m / 1000.0 * 1000.0).round() / 1000.0,
            "by_wave_type": wave_types,
        },
        "environmental_disturbers": ds.sim.disturb_manager.as_ref().map(|d| json!({
            "source": d.source,
            "disturbers": d.disturbers.len(),
        })),
    })
}

fn build_water_quads_geojson(quads: &[(f32, &WaterQuad)]) -> Value {
    let features: Vec<Value> = quads
        .iter()
        .map(|&(sea_level, q)| {
            let mut ring = q.polygon_2d();
            if let Some(&first) = ring.first() {
                ring.push(first);
            }
            json!({
                "type": "Feature",
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [ring],
                },
                "properties": {
                    "index": q.index,
                    "z": q.z,
                    "offset": q.offset,
                    "quad_type": q.quad_type,
                    "shape": q.shape,
                    "body_class": q.body_class(sea_level),
                    "area_m2": q.area_m2,
                    "alphas": q.alphas,
                    "is_invisible": q.is_invisible,
                    "has_limited_depth": q.has_limited_depth,
                    "no_stencil": q.no_stencil,
                }
            })
        })
        .collect();
    json!({
        "type": "FeatureCollection",
        "features": features,
    })
}

fn build_shore_waves_geojson(patches: &[&ShoreWavePatch]) -> Value {
    let mut features = Vec::with_capacity(patches.len() * 2);
    for p in patches {
        if p.control_points.len() >= 2 {
            let mut coords: Vec<[f32; 2]> = p.control_points.iter().map(|c| c.position).collect();
            if p.is_loop {
                coords.push(coords[0]);
            }
            features.push(json!({
                "type": "Feature",
                "geometry": {
                    "type": "LineString",
                    "coordinates": coords,
                },
                "properties": {
                    "feature_kind": "shore_wave_spline",
                    "patch_index": p.index,
                    "wave_type": p.wave_type,
                    "is_loop": p.is_loop,
                    "control_points": p.control_points.len(),
                    "length_m": (p.length_m * 100.0).round() / 100.0,
                    "mean_max_distance_m": (p.mean_max_distance_m * 100.0).round() / 100.0,
                    "mean_amplitude": (p.mean_amplitude * 1000.0).round() / 1000.0,
                }
            }));
        }
        if let Some(ring) = p.runup_polygon_2d() {
            features.push(json!({
                "type": "Feature",
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [ring],
                },
                "properties": {
                    "feature_kind": "shore_wave_runup_zone",
                    "patch_index": p.index,
                    "wave_type": p.wave_type,
                    "length_m": (p.length_m * 100.0).round() / 100.0,
                    "mean_max_distance_m": (p.mean_max_distance_m * 100.0).round() / 100.0,
                    "mean_amplitude": (p.mean_amplitude * 1000.0).round() / 1000.0,
                }
            }));
        }
    }
    json!({
        "type": "FeatureCollection",
        "features": features,
    })
}

fn build_water_quads_glb(quads: &[(f32, &WaterQuad)]) -> Vec<u8> {
    let classes: [(&str, [f32; 4]); 3] = [
        ("ocean_or_sea_level", [0.07, 0.32, 0.58, 0.78]),
        ("inland_elevated", [0.14, 0.56, 0.72, 0.80]),
        ("below_sea_level", [0.18, 0.28, 0.45, 0.80]),
    ];

    let mut mats = Vec::new();
    let mut groups = Vec::new();

    for (cls_name, rgba) in classes {
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut normals: Vec<[f32; 3]> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();

        for &(sea_level, q) in quads {
            if q.body_class(sea_level) != cls_name {
                continue;
            }
            let poly = q.polygon_2d();
            let base = positions.len() as u32;
            for pt in &poly {
                positions.push([pt[0], pt[1], q.z]);
                normals.push([0.0, 0.0, 1.0]);
            }
            if poly.len() == 3 {
                indices.extend_from_slice(&[base, base + 1, base + 2]);
            } else if poly.len() == 4 {
                indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
            }
        }

        if indices.is_empty() {
            continue;
        }
        let mi = mats.len();
        mats.push(Material {
            name: cls_name.to_string(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({
                "pbrMetallicRoughness": {
                    "baseColorFactor": rgba,
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.08
                },
                "alphaMode": "BLEND",
                "doubleSided": true
            }),
            extras: json!({"water_class": cls_name}),
        });
        groups.push(NodeGroup {
            name: cls_name.to_string(),
            prims: vec![TriPrim {
                name: cls_name.to_string(),
                positions,
                normals: Some(normals),
                tangents: None,
                uvs: Vec::new(),
                colors: None,
                colors1: None,
                regions: None,
                tint: None,
                indices,
                material: Some(mi),
                joints: None,
                weights: None,
                joints1: None,
                weights1: None,
                morphs: Vec::new(),
            }],
        });
    }

    crate::gltf::mesh_glb(
        "water_quads",
        &groups,
        &mats,
        &[],
        json!({"coordinates": "world space (RAGE Z-up converted to glTF Y-up)"}),
    )
}

fn write_json(path: &Path, v: &Value) -> Result<()> {
    crate::atomic::write(path, serde_json::to_vec_pretty(v)?)?;
    Ok(())
}

/// Export decoded `WaterData` quads and structured ocean/shore-wave configs into
/// `<out>/water_quads/`.
pub fn export_dataset(levels_id: &str, ds: &Dataset, filter: &Filter, write_glb: bool, out_root: &Path) -> Result<Value> {
    let dir = out_root.join("water_quads");
    fs::create_dir_all(&dir)?;

    let quads = filter_quads(ds, filter);
    let patches = filter_patches(ds, filter);
    let mut sum = summarize(levels_id, ds, filter);

    write_json(&dir.join("summary.json"), &sum)?;

    let quads_json = json!({
        "files": ds.water_files.iter().map(|wf| json!({
            "entry_id": wf.entry_id,
            "sea_level_m": wf.sea_level_m,
            "secondary_count": wf.secondary_count,
            "global_params": wf.global_params,
            "enums": wf.enums,
        })).collect::<Vec<_>>(),
        "quads": quads.iter().map(|&(sea_level, q)| json!({
            "index": q.index,
            "min_x": q.min_x, "min_y": q.min_y, "max_x": q.max_x, "max_y": q.max_y,
            "z": q.z, "offset": q.offset,
            "quad_type": q.quad_type, "shape": q.shape,
            "body_class": q.body_class(sea_level),
            "area_m2": q.area_m2,
            "alphas": q.alphas,
            "is_invisible": q.is_invisible,
            "has_limited_depth": q.has_limited_depth,
            "no_stencil": q.no_stencil,
            "raw_u8_hi": q.raw_u8_hi,
            "raw_f10": q.raw_f10,
            "raw_flags": q.raw_flags,
            "raw_u16": q.raw_u16,
            "raw_b26": q.raw_b26,
        })).collect::<Vec<_>>(),
    });
    write_json(&dir.join("water_quads.json"), &quads_json)?;
    write_json(&dir.join("water_quads.geojson"), &build_water_quads_geojson(&quads))?;

    let ocean_sim_json = json!({
        "ocean_sim_presets": ds.sim.ocean_sim_presets,
        "ocean_wave_calming_curves": ds.sim.ocean_wave_calming_curves,
        "patch_constants": ds.sim.patch_constants,
        "environmental_disturbers": ds.sim.disturb_manager,
    });
    write_json(&dir.join("ocean_sim.json"), &ocean_sim_json)?;

    write_json(
        &dir.join("shore_waves.json"),
        &json!({
            "source": ds.sim.shore_wave_placement.as_ref().map(|s| s.source.as_str()),
            "patches": patches,
        }),
    )?;
    write_json(&dir.join("shore_waves.geojson"), &build_shore_waves_geojson(&patches))?;

    let mut written_glb = false;
    if write_glb && !quads.is_empty() {
        let glb = build_water_quads_glb(&quads);
        crate::atomic::write(&dir.join("water_quads.glb"), glb)?;
        written_glb = true;
    }

    sum["out"] = json!(dir);
    sum["glb_written"] = json!(written_glb);
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_quad(quad_type: u8, z: f32) -> WaterQuad {
        WaterQuad {
            index: 0,
            min_x: 100,
            min_y: 200,
            max_x: 140,
            max_y: 220,
            z,
            offset: 0.0,
            quad_type,
            shape: WaterQuad::shape_name(quad_type),
            alphas: [26, 26, 26, 26],
            is_invisible: false,
            has_limited_depth: false,
            no_stencil: false,
            area_m2: WaterQuad::compute_area_m2(100, 200, 140, 220, quad_type),
            raw_u8_hi: [0; 4],
            raw_f10: 0.0,
            raw_flags: [2, 2, 2, 2],
            raw_u16: [0, 0],
            raw_b26: true,
        }
    }

    fn signed_area(poly: &[[f32; 2]]) -> f32 {
        let mut s = 0.0f32;
        for i in 0..poly.len() {
            let a = poly[i];
            let b = poly[(i + 1) % poly.len()];
            s += a[0] * b[1] - b[0] * a[1];
        }
        0.5 * s
    }

    #[test]
    fn water_quad_polygons_are_ccw_and_exact_area() {
        // 40 m x 20 m = 800 m^2 full rect, 400 m^2 right triangles
        let q0 = sample_quad(0, 0.3);
        assert_eq!(q0.polygon_2d().len(), 4);
        assert!((signed_area(&q0.polygon_2d()) - 800.0).abs() < 1e-4);
        assert!((q0.area_m2 - 800.0).abs() < 1e-6);

        for t in 1..=4 {
            let qt = sample_quad(t, 0.3);
            let poly = qt.polygon_2d();
            assert_eq!(poly.len(), 3, "type {t} should be a triangle");
            assert!(
                (signed_area(&poly) - 400.0).abs() < 1e-4,
                "type {t} should be CCW with area 400"
            );
            assert!((qt.area_m2 - 400.0).abs() < 1e-6);
        }
    }

    #[test]
    fn water_quad_body_classification_and_bbox() {
        assert_eq!(sample_quad(0, 0.30).body_class(0.30), "ocean_or_sea_level");
        assert_eq!(sample_quad(0, 28.69).body_class(0.30), "inland_elevated");
        assert_eq!(sample_quad(0, -4.71).body_class(0.30), "below_sea_level");

        let q = sample_quad(0, 0.30);
        assert!(q.overlaps_bbox([90.0, 190.0, 110.0, 210.0]));
        assert!(!q.overlaps_bbox([150.0, 200.0, 200.0, 250.0]));
    }

    #[test]
    fn ocean_sim_and_shore_wave_xml_parsing() {
        let ocean_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<OceanSimPresets>
  <Presets>
    <Item>
      <Name>Open Ocean</Name>
      <Id value="1.000000" />
      <Octaves>
        <Item><ControlPoints content="vector2_array">0.0 0.5 1.0 0.9</ControlPoints></Item>
      </Octaves>
      <Location x="10.0" y="20.0" z="30.0" />
      <Direction x="1.0" y="0.0" z="0.0" />
    </Item>
  </Presets>
  <WavefrontShapeR><Item><ControlPoints content="vector2_array">0.0 0.0 1.0 1.0</ControlPoints></Item></WavefrontShapeR>
</OceanSimPresets>
<?xml version="1.0" encoding="UTF-8"?>
<OceanWaveCalmingCurves>
  <Curves>
    <Item><ControlPoints content="vector2_array">0.2 0.0 0.8 0.5</ControlPoints></Item>
  </Curves>
</OceanWaveCalmingCurves>"#;
        let docs = timecycle::parse_xml_all(ocean_xml).unwrap();
        assert_eq!(docs.len(), 2);
        let presets = parse_ocean_sim_presets("test", &docs[0]);
        assert_eq!(presets.presets.len(), 1);
        assert_eq!(presets.presets[0].name, "Open Ocean");
        assert!((presets.presets[0].eval_octave(0, 0.5).unwrap() - 0.7).abs() < 1e-5);
        assert_eq!(presets.wavefront_shapes["R"].len(), 2);

        let calming = parse_calming_curves("test", &docs[1]);
        assert_eq!(calming.curves.len(), 1);
        assert_eq!(calming.curves[0], vec![[0.2, 0.0], [0.8, 0.5]]);

        let shore_xml = r#"<ShoreWavePlacementData>
  <Patches>
    <item>
      <loop value="false" />
      <waveType value="1" />
      <ControlPoints>
        <item>
          <position x="0.0" y="0.0" />
          <direction x="0.0" y="1.0" />
          <lateralCoord value="0.0" />
          <maxDistance value="50.0" />
          <amplitude value="1.0" />
        </item>
        <item>
          <position x="100.0" y="0.0" />
          <direction x="0.0" y="1.0" />
          <lateralCoord value="1.0" />
          <maxDistance value="50.0" />
          <amplitude value="0.8" />
        </item>
      </ControlPoints>
    </item>
  </Patches>
</ShoreWavePlacementData>"#;
        let sw = parse_shore_wave_placement("test", &timecycle::parse_xml(shore_xml).unwrap());
        assert_eq!(sw.patches.len(), 1);
        assert!((sw.patches[0].length_m - 100.0).abs() < 1e-4);
        assert!((sw.patches[0].mean_max_distance_m - 50.0).abs() < 1e-4);
        let ring = sw.patches[0].runup_polygon_2d().unwrap();
        assert_eq!(ring.len(), 5);
        assert_eq!(ring[0], [0.0, 0.0]);
        assert_eq!(ring[2], [100.0, 50.0]);
        assert_eq!(ring[3], [0.0, 50.0]);
    }

    #[test]
    fn water_quads_glb_is_valid_binary_gltf() {
        let q0 = sample_quad(0, 0.3);
        let q1 = sample_quad(2, 25.0);
        let glb = build_water_quads_glb(&[(0.3, &q0), (0.3, &q1)]);
        assert!(glb.len() > 20);
        assert_eq!(&glb[0..4], b"glTF");
    }
}
