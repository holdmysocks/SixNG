//! World car-park & parked-vehicle generator decoder (`CCarParkManager`
//! `0x447b8fe0` PSO in `levels.rpf`, `sixng carparks`).
//!
//! GTA VI replaces GTA V's legacy per-ymap `CMapData.carGenerators` array
//! (empty in retail `levels.rpf`) with a unified world `CCarParkManager` PSO:
//!
//! ```text
//! CCarParkManager (0x447b8fe0, 1936 B):
//!   +0x50 CarParks        (0x6a304b55): array<*CCarPark (0x8fec9510, 240 B)>
//!   +0x60 DensityProfiles (0x9215da8e): array<*DensityProfile (0x55182e04, 120 B)>
//!
//! CCarPark (0x8fec9510, 240 B):
//!   +0x00 ParkingZones (0x3df14c9a): array<*CParkingZoneGrid | *CParkingZoneCurve>
//!   +0x10 Entrances    (0x7bf6e742): array<CCarParkEntrance (0xfbd8f84e, 32 B)>
//!   +0x20 Weights      (0x286c1f5e): array<VehicleWeight (0x5cbf4ae1, 8 B)>
//!   +0x30 TagHashes    (0xdb3381a8): array<u32>
//!   +0x80 vPosition    (0x6d629b08): vec3 (world Z-up metres)
//!   +0x90 vOrientation (0xdfb78f32): vec3 (Euler radians)
//!   +0xA0 vScale       (0x6ba34b10): vec3 (lot box extents in metres)
//!   +0xB0 Name         (0xacec22be): u32 joaat
//!   +0xB4 DensityName  (0xfcab2409): u32 joaat -> DensityProfile.Name
//!   +0xBC FlagsA       (0xd19b1cd6): u32 bitset (LENM 0x1cfbac7f, 11 bits)
//!   +0xC0 FlagsB       (0x1eb38068): u32 bitset (LENM 0xb8f18c53, 18 bits)
//!   +0xD8 fMinY        (0xad551169): f32
//!   +0xDC fMaxY        (0xf4a9eab1): f32
//!
//! CParkingZoneGrid (0xc1e82af8, 136 B):
//!   +0x18 Flags        (0xf14fa144): u32 bitset (LENM 0xede4e2b5, 13 bits)
//!   +0x28 SpacingA     (0x0691d0c1): f32
//!   +0x2C SpacingB     (0x760bc3a9): f32
//!   +0x3C FillRatio    (0x5534697f): f32
//!   +0x50 vScale       (0x6ba34b10): vec3 (strip length, bay depth, height)
//!   +0x5C NumSpaces    (0x26700783): u8   (parked-vehicle bay count)
//!   +0x60 vPosition    (0x6d629b08): vec3
//!   +0x6C vOrientation (0xdfb78f32): vec3 (Euler radians)
//!
//! CParkingZoneCurve (0x627a945e, 136 B):
//!   +0x18..+0x5C same base fields as CParkingZoneGrid
//!   +0x68 vCenter      (0x4f01dc0b): vec3 (arc center)
//!   +0x74 fArcLength   (0xcb2b7916): f32
//!   +0x78 fRadius      (0x12ce4b36): f32
//!   +0x7C fHeading     (0xf2b6320d): f32
//!   +0x80 fYaw         (0x5b3dc93f): f32
//!   +0x84 Clockwise    (0xac42afa2): bool
//!
//! CCarParkEntrance (0xfbd8f84e, 32 B):
//!   +0x00 vPosition    (0x6d629b08): vec3
//!   +0x10 EntranceType (0x0a95a200): u32 enum (0/1)
//!
//! DensityProfile (0x55182e04, 120 B):
//!   +0x00 Name         (0xacec22be): u32 joaat
//!   +0x04 Densities    (0x26f77571): f32[12] (2-hour occupancy bins 00:00..24:00)
//! ```

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::gltf::{Material, NodeGroup, TriPrim};
use crate::meta7a::Meta;
use crate::pso::{self, EnumDef};
use crate::scan::Entry;
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

pub const CAR_PARK_MANAGER_STRUCT: u32 = 0x447b_8fe0;
pub const CAR_PARK_STRUCT: u32 = 0x8fec_9510;
pub const PARKING_ZONE_GRID_STRUCT: u32 = 0xc1e8_2af8;
pub const PARKING_ZONE_CURVE_STRUCT: u32 = 0x627a_945e;
pub const CAR_PARK_ENTRANCE_STRUCT: u32 = 0xfbd8_f84e;
pub const DENSITY_PROFILE_STRUCT: u32 = 0x5518_2e04;
pub const VEHICLE_WEIGHT_STRUCT: u32 = 0x5cbf_4ae1;

#[derive(Debug, Clone, Serialize)]
pub struct DensityProfile {
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 12 two-hour occupancy density bins across the 24-hour day (00:00..24:00).
    pub densities_2h: [f32; 12],
}

#[derive(Debug, Clone, Serialize)]
pub struct VehicleWeight {
    pub model_or_group_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub weight: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CarParkEntrance {
    pub position: [f32; 3],
    pub entrance_type: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ParkingZone {
    Grid {
        position: [f32; 3],
        orientation: [f32; 3],
        scale: [f32; 3],
        num_spaces: u8,
        flags: u32,
        spacing_a: f32,
        spacing_b: f32,
        fill_ratio: f32,
    },
    Curve {
        center: [f32; 3],
        scale: [f32; 3],
        arc_length: f32,
        radius: f32,
        heading: f32,
        yaw: f32,
        clockwise: bool,
        num_spaces: u8,
        flags: u32,
        spacing_a: f32,
        spacing_b: f32,
        fill_ratio: f32,
    },
}

impl ParkingZone {
    pub fn num_spaces(&self) -> u8 {
        match self {
            Self::Grid { num_spaces, .. } | Self::Curve { num_spaces, .. } => *num_spaces,
        }
    }

    pub fn is_curve(&self) -> bool {
        matches!(self, Self::Curve { .. })
    }

    /// 2D world-space CCW footprint polygon (RAGE XY metres).
    pub fn footprint_2d(&self) -> Vec<[f32; 2]> {
        match *self {
            Self::Grid { position, orientation, scale, .. } => {
                obb_footprint_2d([position[0], position[1]], scale[0], scale[1], orientation[2])
            }
            Self::Curve { center, scale, arc_length, radius, heading, clockwise, .. } => {
                curve_footprint_2d([center[0], center[1]], radius, arc_length, heading, scale[1].max(2.5), clockwise)
            }
        }
    }

    pub fn elevation_z(&self) -> f32 {
        match *self {
            Self::Grid { position, .. } => position[2],
            Self::Curve { center, .. } => center[2],
        }
    }

    pub fn height_z(&self) -> f32 {
        match *self {
            Self::Grid { scale, .. } | Self::Curve { scale, .. } => scale[2].clamp(0.5, 20.0),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CarPark {
    pub index: usize,
    pub name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub density_name_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub density_name: Option<String>,
    pub position: [f32; 3],
    pub orientation: [f32; 3],
    pub scale: [f32; 3],
    pub flags_a: u32,
    pub flags_b: u32,
    pub min_y: f32,
    pub max_y: f32,
    pub param_e0: f32,
    pub param_e4: f32,
    pub param_e8: f32,
    pub param_ec: u8,
    pub param_ed: bool,
    pub total_spaces: usize,
    pub zones: Vec<ParkingZone>,
    pub entrances: Vec<CarParkEntrance>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<VehicleWeight>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tag_hashes: Vec<String>,
}

impl CarPark {
    pub fn footprint_2d(&self) -> Vec<[f32; 2]> {
        obb_footprint_2d(
            [self.position[0], self.position[1]],
            self.scale[0].max(1.0),
            self.scale[1].max(1.0),
            self.orientation[2],
        )
    }

    pub fn in_bbox(&self, bbox: [f32; 4]) -> bool {
        let half_x = self.scale[0].abs().max(self.scale[1].abs()) * 0.5;
        self.position[0] + half_x >= bbox[0]
            && self.position[0] - half_x <= bbox[2]
            && self.position[1] + half_x >= bbox[1]
            && self.position[1] - half_x <= bbox[3]
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CarParkManagerFile {
    pub entry_id: String,
    pub carparks: Vec<CarPark>,
    pub density_profiles: Vec<DensityProfile>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub enums: BTreeMap<String, Vec<(i64, String)>>,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub bbox: Option<[f32; 4]>,
    pub min_spaces: Option<usize>,
}

// ============================================================================
// Geometry helpers
// ============================================================================

/// Rotated 2D rectangle (CCW) centered at `center` with full dimensions `(sx, sy)`
/// rotated by `yaw_rad` around +Z.
pub fn obb_footprint_2d(center: [f32; 2], sx: f32, sy: f32, yaw_rad: f32) -> Vec<[f32; 2]> {
    let hx = sx.abs() * 0.5;
    let hy = sy.abs() * 0.5;
    let (s, c) = yaw_rad.sin_cos();
    let corners = [[-hx, -hy], [hx, -hy], [hx, hy], [-hx, hy]];
    corners
        .iter()
        .map(|&[lx, ly]| [center[0] + lx * c - ly * s, center[1] + lx * s + ly * c])
        .collect()
}

/// Sampled 2D ribbon polygon for a curved parking arc (`CParkingZoneCurve`).
pub fn curve_footprint_2d(
    center: [f32; 2],
    radius: f32,
    arc_length: f32,
    heading: f32,
    width: f32,
    clockwise: bool,
) -> Vec<[f32; 2]> {
    let r = radius.abs().max(1.0);
    let sweep = if arc_length.abs() > 1e-4 {
        (arc_length.abs() / r).min(std::f32::consts::TAU * 0.99)
    } else {
        0.5
    };
    let sign = if clockwise { -1.0 } else { 1.0 };
    let steps = ((sweep / 0.2).ceil() as usize).clamp(4, 24);
    let hw = width.abs() * 0.5;
    let r_in = (r - hw).max(0.25);
    let r_out = r + hw;

    let mut poly = Vec::with_capacity((steps + 1) * 2);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = heading + sign * (t - 0.5) * sweep;
        poly.push([center[0] + r_out * a.cos(), center[1] + r_out * a.sin()]);
    }
    for i in (0..=steps).rev() {
        let t = i as f32 / steps as f32;
        let a = heading + sign * (t - 0.5) * sweep;
        poly.push([center[0] + r_in * a.cos(), center[1] + r_in * a.sin()]);
    }
    poly
}

fn push_extruded_poly(
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    indices: &mut Vec<u32>,
    poly: &[[f32; 2]],
    z_bot: f32,
    z_top: f32,
) {
    if poly.len() < 3 {
        return;
    }
    // Top cap (fan from vertex 0)
    let base_top = positions.len() as u32;
    for &[x, y] in poly {
        positions.push([x, y, z_top]);
        normals.push([0.0, 0.0, 1.0]);
    }
    for i in 1..(poly.len() - 1) {
        indices.extend_from_slice(&[base_top, base_top + i as u32, base_top + i as u32 + 1]);
    }
    // Side walls
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = (dx * dx + dy * dy).sqrt().max(1e-6);
        let n = [dy / len, -dx / len, 0.0];
        let base = positions.len() as u32;
        positions.push([a[0], a[1], z_bot]);
        positions.push([b[0], b[1], z_bot]);
        positions.push([b[0], b[1], z_top]);
        positions.push([a[0], a[1], z_top]);
        for _ in 0..4 {
            normals.push(n);
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

// ============================================================================
// PSO Parsing (`CCarParkManager` 0x447b8fe0)
// ============================================================================

fn iter_array(meta: &Meta, arr_off: usize, inline_stride: usize) -> Vec<(u32, usize)> {
    let r = meta.r;
    if arr_off + 10 > r.sys.len() {
        return Vec::new();
    }
    let cnt = r.u16(arr_off + 8) as usize;
    if cnt == 0 {
        return Vec::new();
    }
    let Some((bh, base)) = meta.ptr(r.u64(arr_off)) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(cnt);
    if bh == 7 {
        // Array of 8-byte pool-reference pointers
        for i in 0..cnt {
            let p = base + i * 8;
            if p + 8 > r.sys.len() {
                break;
            }
            if let Some(target) = meta.ptr(r.u64(p)) {
                out.push(target);
            }
        }
    } else if inline_stride > 0 {
        for i in 0..cnt {
            let p = base + i * inline_stride;
            if p + inline_stride > r.sys.len() {
                break;
            }
            out.push((bh, p));
        }
    }
    out
}

fn iter_array_5c(meta: &Meta, arr_off: usize, inline_stride: usize) -> Vec<(u32, usize)> {
    let r = meta.r;
    if arr_off + 16 > r.sys.len() {
        return Vec::new();
    }
    let cnt = r.u32(arr_off) as usize;
    if cnt == 0 || cnt > 100_000 {
        return Vec::new();
    }
    let Some((bh, base)) = meta.ptr(r.u64(arr_off + 8)) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(cnt);
    if bh == 7 {
        for i in 0..cnt {
            let p = base + i * 8;
            if p + 8 > r.sys.len() {
                break;
            }
            if let Some(target) = meta.ptr(r.u64(p)) {
                out.push(target);
            }
        }
    } else if inline_stride > 0 {
        for i in 0..cnt {
            let p = base + i * inline_stride;
            if p + inline_stride > r.sys.len() {
                break;
            }
            out.push((bh, p));
        }
    }
    out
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

fn lookup_name(h: u32) -> Option<String> {
    if h == 0 {
        return None;
    }
    if h == 0xe4df_46d5 {
        return Some("DEFAULT".to_string());
    }
    crate::names::lookup(h, crate::names::Ctx::Field)
}

/// Parse a `CCarParkManager` (`0x447b8fe0`) PSO buffer. Returns `None` if the
/// PSO does not contain `CCarParkManager`.
pub fn parse_carpark_manager_pso(entry_id: &str, data: &[u8]) -> Option<CarParkManagerFile> {
    let pso = pso::parse(data)?;
    if !pso.structs.contains_key(&CAR_PARK_MANAGER_STRUCT) {
        return None;
    }
    let meta = pso.meta();
    let r = meta.r;
    let root_off = *meta.objects(CAR_PARK_MANAGER_STRUCT).first()?;

    // 1. Density profiles (+0x60)
    let mut density_profiles = Vec::new();
    for (_, o) in iter_array(&meta, root_off + 0x60, 120) {
        if o + 52 > r.sys.len() {
            continue;
        }
        let h = r.u32(o);
        let mut densities_2h = [0.0f32; 12];
        for (i, slot) in densities_2h.iter_mut().enumerate() {
            *slot = r.f32(o + 4 + i * 4);
        }
        density_profiles.push(DensityProfile {
            name_hash: format!("{h:08x}"),
            name: lookup_name(h),
            densities_2h,
        });
    }

    // 2. CarParks (+0x50)
    let mut carparks = Vec::new();
    for (index, (_, o)) in iter_array(&meta, root_off + 0x50, 240).into_iter().enumerate() {
        if o + 240 > r.sys.len() {
            continue;
        }
        // ParkingZones (+0x00)
        let mut zones = Vec::new();
        for (zbh, zo) in iter_array(&meta, o, 136) {
            if zo + 136 > r.sys.len() {
                continue;
            }
            let flags = r.u32(zo + 0x18);
            let spacing_a = r.f32(zo + 0x28);
            let spacing_b = r.f32(zo + 0x2C);
            let fill_ratio = r.f32(zo + 0x3C);
            let scale = [r.f32(zo + 0x50), r.f32(zo + 0x54), r.f32(zo + 0x58)];
            let num_spaces = r.sys[zo + 0x5C];
            if zbh == PARKING_ZONE_CURVE_STRUCT {
                let center = [r.f32(zo + 0x68), r.f32(zo + 0x6C), r.f32(zo + 0x70)];
                let arc_length = r.f32(zo + 0x74);
                let radius = r.f32(zo + 0x78);
                let heading = r.f32(zo + 0x7C);
                let yaw = r.f32(zo + 0x80);
                let clockwise = r.sys.get(zo + 0x84).copied().unwrap_or(0) != 0;
                zones.push(ParkingZone::Curve {
                    center,
                    scale,
                    arc_length,
                    radius,
                    heading,
                    yaw,
                    clockwise,
                    num_spaces,
                    flags,
                    spacing_a,
                    spacing_b,
                    fill_ratio,
                });
            } else {
                let position = [r.f32(zo + 0x60), r.f32(zo + 0x64), r.f32(zo + 0x68)];
                let orientation = [r.f32(zo + 0x6C), r.f32(zo + 0x70), r.f32(zo + 0x74)];
                zones.push(ParkingZone::Grid {
                    position,
                    orientation,
                    scale,
                    num_spaces,
                    flags,
                    spacing_a,
                    spacing_b,
                    fill_ratio,
                });
            }
        }

        // Entrances (+0x10)
        let mut entrances = Vec::new();
        for (_, eo) in iter_array(&meta, o + 0x10, 32) {
            if eo + 20 > r.sys.len() {
                continue;
            }
            entrances.push(CarParkEntrance {
                position: [r.f32(eo), r.f32(eo + 4), r.f32(eo + 8)],
                entrance_type: r.u32(eo + 0x10),
            });
        }

        // Vehicle weights (+0x20)
        let mut weights = Vec::new();
        for (_, wo) in iter_array(&meta, o + 0x20, 8) {
            if wo + 8 > r.sys.len() {
                continue;
            }
            let h = r.u32(wo);
            weights.push(VehicleWeight {
                model_or_group_hash: format!("{h:08x}"),
                name: lookup_name(h),
                weight: r.u32(wo + 4),
            });
        }

        // Tag hashes (+0x30, PSO 0x5c count-first array: u32 count, u32 cap, u64 ptr)
        let mut tag_hashes = Vec::new();
        for (_, ho) in iter_array_5c(&meta, o + 0x30, 4) {
            if ho + 4 <= r.sys.len() {
                tag_hashes.push(format!("{:08x}", r.u32(ho)));
            }
        }

        let position = [r.f32(o + 0x80), r.f32(o + 0x84), r.f32(o + 0x88)];
        let orientation = [r.f32(o + 0x90), r.f32(o + 0x94), r.f32(o + 0x98)];
        let scale = [r.f32(o + 0xA0), r.f32(o + 0xA4), r.f32(o + 0xA8)];
        let name_h = r.u32(o + 0xB0);
        let dens_h = r.u32(o + 0xB4);
        let flags_a = r.u32(o + 0xBC);
        let flags_b = r.u32(o + 0xC0);
        let min_y = r.f32(o + 0xD8);
        let max_y = r.f32(o + 0xDC);
        let param_e0 = r.f32(o + 0xE0);
        let param_e4 = r.f32(o + 0xE4);
        let param_e8 = r.f32(o + 0xE8);
        let param_ec = r.sys[o + 0xEC];
        let param_ed = r.sys[o + 0xED] != 0;
        let total_spaces: usize = zones.iter().map(|z| z.num_spaces() as usize).sum();

        carparks.push(CarPark {
            index,
            name_hash: format!("{name_h:08x}"),
            name: lookup_name(name_h),
            density_name_hash: format!("{dens_h:08x}"),
            density_name: lookup_name(dens_h),
            position,
            orientation,
            scale,
            flags_a,
            flags_b,
            min_y,
            max_y,
            param_e0,
            param_e4,
            param_e8,
            param_ec,
            param_ed,
            total_spaces,
            zones,
            entrances,
            weights,
            tag_hashes,
        });
    }

    Some(CarParkManagerFile {
        entry_id: entry_id.to_string(),
        carparks,
        density_profiles,
        enums: format_enums(&pso.enums),
    })
}

/// Scan `Kind::Pso` entries in `archive` (typically `levels.rpf`) for
/// `CCarParkManager` (`0x447b8fe0`) PSO files.
pub fn scan_archive(archive: &ArchiveInfo, entries: &[&Entry]) -> Vec<CarParkManagerFile> {
    let psos: Vec<&Entry> = entries.iter().copied().filter(|e| e.kind == Kind::Pso).collect();
    let mut files: Vec<CarParkManagerFile> = psos
        .par_iter()
        .filter_map(|e| {
            let data = crate::scan::read_entry(&archive.path, e).ok()?;
            parse_carpark_manager_pso(&e.id, &data)
        })
        .collect();
    files.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    files
}

// ============================================================================
// Summaries, GeoJSON & GLB Export
// ============================================================================

fn filter_carparks<'a>(files: &'a [CarParkManagerFile], filter: &Filter) -> Vec<&'a CarPark> {
    files
        .iter()
        .flat_map(|f| f.carparks.iter())
        .filter(|cp| {
            if let Some(bb) = filter.bbox {
                if !cp.in_bbox(bb) {
                    return false;
                }
            }
            if let Some(ms) = filter.min_spaces {
                if cp.total_spaces < ms {
                    return false;
                }
            }
            true
        })
        .collect()
}

pub fn summarize(archive_id: &str, files: &[CarParkManagerFile], filter: &Filter) -> Value {
    let cps = filter_carparks(files, filter);
    let mut grid_zones = 0usize;
    let mut curve_zones = 0usize;
    let mut total_spaces = 0usize;
    let mut total_entrances = 0usize;
    let mut entrance_types: BTreeMap<u32, usize> = BTreeMap::new();
    let mut total_weights = 0usize;
    let mut total_tags = 0usize;
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];

    for cp in &cps {
        for k in 0..3 {
            if cp.position[k].is_finite() {
                bmin[k] = bmin[k].min(cp.position[k]);
                bmax[k] = bmax[k].max(cp.position[k]);
            }
        }
        total_spaces += cp.total_spaces;
        for z in &cp.zones {
            if z.is_curve() {
                curve_zones += 1;
            } else {
                grid_zones += 1;
            }
        }
        total_entrances += cp.entrances.len();
        for e in &cp.entrances {
            *entrance_types.entry(e.entrance_type).or_default() += 1;
        }
        total_weights += cp.weights.len();
        total_tags += cp.tag_hashes.len();
    }

    let density_profiles: usize = files.iter().map(|f| f.density_profiles.len()).sum();

    json!({
        "archive": archive_id,
        "files": files.iter().map(|f| json!({
            "entry_id": f.entry_id,
            "carparks": f.carparks.len(),
            "density_profiles": f.density_profiles.len(),
        })).collect::<Vec<_>>(),
        "carparks": cps.len(),
        "parking_zones": {
            "total": grid_zones + curve_zones,
            "grid_strips": grid_zones,
            "curve_arcs": curve_zones,
        },
        "total_parking_spaces": total_spaces,
        "entrances": {
            "total": total_entrances,
            "by_type": entrance_types,
        },
        "vehicle_weights": total_weights,
        "tag_hashes": total_tags,
        "density_profiles": density_profiles,
        "world_bounds": if bmin[0].is_finite() { json!({"min": bmin, "max": bmax}) } else { Value::Null },
    })
}

fn build_geojson(cps: &[&CarPark]) -> Value {
    let mut features = Vec::new();
    for cp in cps {
        let mut ring = cp.footprint_2d();
        if let Some(&first) = ring.first() {
            ring.push(first);
        }
        features.push(json!({
            "type": "Feature",
            "geometry": {"type": "Polygon", "coordinates": [ring]},
            "properties": {
                "feature_kind": "carpark_lot",
                "carpark_index": cp.index,
                "name_hash": cp.name_hash,
                "density_name_hash": cp.density_name_hash,
                "z": cp.position[2],
                "zones": cp.zones.len(),
                "total_spaces": cp.total_spaces,
                "entrances": cp.entrances.len(),
            }
        }));

        for (zi, z) in cp.zones.iter().enumerate() {
            let mut zring = z.footprint_2d();
            if let Some(&first) = zring.first() {
                zring.push(first);
            }
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "Polygon", "coordinates": [zring]},
                "properties": {
                    "feature_kind": if z.is_curve() { "parking_zone_curve" } else { "parking_zone_grid" },
                    "carpark_index": cp.index,
                    "zone_index": zi,
                    "num_spaces": z.num_spaces(),
                    "z": z.elevation_z(),
                }
            }));
        }

        for (ei, e) in cp.entrances.iter().enumerate() {
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [e.position[0], e.position[1]]},
                "properties": {
                    "feature_kind": "carpark_entrance",
                    "carpark_index": cp.index,
                    "entrance_index": ei,
                    "entrance_type": e.entrance_type,
                    "z": e.position[2],
                }
            }));
        }
    }
    json!({"type": "FeatureCollection", "features": features})
}

fn build_glb(cps: &[&CarPark]) -> Vec<u8> {
    let mut lot_pos = Vec::new();
    let mut lot_nrm = Vec::new();
    let mut lot_idx = Vec::new();

    let mut zone_pos = Vec::new();
    let mut zone_nrm = Vec::new();
    let mut zone_idx = Vec::new();

    let mut ent_pos = Vec::new();
    let mut ent_nrm = Vec::new();
    let mut ent_idx = Vec::new();

    for cp in cps {
        let poly = cp.footprint_2d();
        push_extruded_poly(&mut lot_pos, &mut lot_nrm, &mut lot_idx, &poly, cp.position[2], cp.position[2] + 0.35);

        for z in &cp.zones {
            let zpoly = z.footprint_2d();
            let zb = z.elevation_z();
            push_extruded_poly(&mut zone_pos, &mut zone_nrm, &mut zone_idx, &zpoly, zb, zb + 1.4);
        }

        for e in &cp.entrances {
            let epoly = obb_footprint_2d([e.position[0], e.position[1]], 2.2, 2.2, 0.0);
            push_extruded_poly(&mut ent_pos, &mut ent_nrm, &mut ent_idx, &epoly, e.position[2], e.position[2] + 2.5);
        }
    }

    let mut mats = Vec::new();
    let mut groups = Vec::new();
    let layers = [
        ("carpark_lots", [0.22, 0.48, 0.85, 0.45], lot_pos, lot_nrm, lot_idx),
        ("parking_zones", [0.95, 0.72, 0.15, 0.78], zone_pos, zone_nrm, zone_idx),
        ("entrances", [0.18, 0.85, 0.42, 0.90], ent_pos, ent_nrm, ent_idx),
    ];
    for (name, rgba, positions, normals, indices) in layers {
        if indices.is_empty() {
            continue;
        }
        let mi = mats.len();
        mats.push(Material {
            name: name.to_string(),
            base_color_uri: None,
            normal_uri: None,
            gltf: json!({
                "pbrMetallicRoughness": {
                    "baseColorFactor": rgba,
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.55
                },
                "alphaMode": "BLEND",
                "doubleSided": true
            }),
            extras: json!({"layer": name}),
        });
        groups.push(NodeGroup {
            name: name.to_string(),
            prims: vec![TriPrim {
                name: name.to_string(),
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
        "carparks",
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

/// Export decoded `CCarParkManager` data into `<out>/carparks/`.
pub fn export_dataset(
    archive_id: &str,
    files: &[CarParkManagerFile],
    filter: &Filter,
    write_glb: bool,
    out_root: &Path,
) -> Result<Value> {
    let dir = out_root.join("carparks");
    fs::create_dir_all(&dir)?;

    let cps = filter_carparks(files, filter);
    let mut sum = summarize(archive_id, files, filter);

    write_json(&dir.join("summary.json"), &sum)?;
    write_json(&dir.join("carparks.json"), &json!({"carparks": cps}))?;
    let profiles: Vec<&DensityProfile> = files.iter().flat_map(|f| f.density_profiles.iter()).collect();
    write_json(&dir.join("density_profiles.json"), &json!({"density_profiles": profiles}))?;
    write_json(&dir.join("carparks.geojson"), &build_geojson(&cps))?;

    let mut glb_written = false;
    if write_glb && !cps.is_empty() {
        crate::atomic::write(&dir.join("carparks.glb"), build_glb(&cps))?;
        glb_written = true;
    }

    sum["out"] = json!(dir);
    sum["glb_written"] = json!(glb_written);
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obb_and_curve_footprints_are_valid() {
        let poly = obb_footprint_2d([10.0, 20.0], 40.0, 10.0, 0.0);
        assert_eq!(poly.len(), 4);
        assert!((poly[0][0] - (-10.0)).abs() < 1e-4);
        assert!((poly[2][0] - 30.0).abs() < 1e-4);

        let arc = curve_footprint_2d([0.0, 0.0], 20.0, 15.0, 0.0, 4.0, false);
        assert!(arc.len() >= 10);
        // Outer points have radius ~22, inner ~18
        let r0 = (arc[0][0] * arc[0][0] + arc[0][1] * arc[0][1]).sqrt();
        let rl = (arc.last().unwrap()[0].powi(2) + arc.last().unwrap()[1].powi(2)).sqrt();
        assert!((r0 - 22.0).abs() < 1e-3);
        assert!((rl - 18.0).abs() < 1e-3);
    }

    #[test]
    fn carpark_glb_builds_valid_binary_gltf() {
        let cp = CarPark {
            index: 0,
            name_hash: "12345678".into(),
            name: None,
            density_name_hash: "e4df46d5".into(),
            density_name: Some("DEFAULT".into()),
            position: [100.0, 200.0, 5.0],
            orientation: [0.0, 0.0, 0.25],
            scale: [30.0, 12.0, 3.0],
            flags_a: 0,
            flags_b: 0,
            min_y: 190.0,
            max_y: 210.0,
            param_e0: 1.0,
            param_e4: 30.0,
            param_e8: 10.0,
            param_ec: 1,
            param_ed: false,
            total_spaces: 8,
            zones: vec![ParkingZone::Grid {
                position: [100.0, 200.0, 5.0],
                orientation: [0.0, 0.0, 0.25],
                scale: [24.0, 5.0, 3.0],
                num_spaces: 8,
                flags: 0,
                spacing_a: 0.0,
                spacing_b: 0.25,
                fill_ratio: 0.85,
            }],
            entrances: vec![CarParkEntrance { position: [85.0, 200.0, 5.0], entrance_type: 0 }],
            weights: vec![],
            tag_hashes: vec![],
        };
        let glb = build_glb(&[&cp]);
        assert!(glb.len() > 20);
        assert_eq!(&glb[0..4], b"glTF");
    }
}
