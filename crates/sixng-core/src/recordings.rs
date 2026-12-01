//! Waypoint recordings (`0xc90d1c34`) and story driving corridor / chase splines (`0x25a62b77`).
//!
//! Both formats are stored as self-describing `0DRPz` (`0x7a`) metadata resources in
//! `data.rpf` and `pack/story000/story000.rpf`:
//!
//! ## 1. Waypoint Recordings (`WAYPOINT_RECORDING_ROOT = 0xc90d_1c34`)
//! - Root struct `0xc90d1c34` (`40 B`):
//!   - `0xf0609b59@+0x00`: array of `0xfc3dbc38` (`80 B` waypoints):
//!     - `0x32302f9a@+0x00`: `vec3` world position `(x, y, z)`
//!     - `0x3822a63d@+0x10`: `f32` heading (radians)
//!     - `0x1dcf3afe@+0x14`: `f32` curvature / turn rate
//!     - `0xe63580e5@+0x18`: `f32` target speed (m/s)
//!     - `0x1560d7b9@+0x1c`, `0xdf12b8ca@+0x20`: `f32` left / right corridor width (m)
//!     - `0x3c983499@+0x24`, `0xfa1fd94e@+0x28`: `f32` grade / pitch scalars
//!     - `0x58dc0971@+0x2c`: `u32` waypoint flags (enum `0x9a594490`, 33 flags)
//!     - `0x74ae05d7@+0x34`, `0x78d3c03f@+0x38`: `i32` link indices (`-1` = none)
//!   - `0x3f921999@+0x10`: optional array of `0x580638b6` (`48 B` secondary assist/stop points)
//!   - `0x58dc0971@+0x20`: `u32` route flags (enum `0x08997100`, 4 flags)
//!
//! ## 2. Driving Corridor / Chase Splines (`CORRIDOR_SPLINE_ROOT = 0x25a6_2b77`)
//! - Root struct `0x25a62b77` (`40 B`):
//!   - `0xf772a4f4@+0x00`: array of `0x255b93d2` (`40 B` spline segments):
//!     - `0x0052a72c@+0x00`: `u32` segment name hash
//!     - `0x92ec8ef2@+0x08`: array of `0x29900f1b` (`96 B` cross-section slices):
//!       - `0x27476c14@+0x00`: `f32` corridor width (m, equals `distance(left, right)`)
//!       - `0xb9387855@+0x20`: `vec3` left curb / edge world position
//!       - `0xdc0e7f69@+0x30`: `vec3` right curb / edge world position
//!       - `0x8d2bca72@+0x40`: `vec3` optimal racing / centerline world position
//!       - `0xd0cd78fa@+0x50`: `vec3` unit forward tangent
//!     - `0x9fabf565@+0x18`: polymorphic array of corridor event records (`0x59c16252`,
//!       `0xfba41772`, `0xdc447b94`, `0x6d3d40d4`), sharing `{name_hash@+0x08,
//!       position@+0x10, slice_start@+0x20, slice_end@+0x30}`.
//!   - `0xa1656224@+0x10`: array of `0xe01c7684` (`32 B` junction/branch links with
//!     incoming `0xf0f1561e` and outgoing `0x5603bca4` arrays of `0x95e831ff`
//!     `{segment_hash, slice_index}`).
//!   - `0xcddf4ad3@+0x20`: `bool` closed/loop flag.

use crate::classify::Kind;
use crate::game::ArchiveInfo;
use crate::meta7a::Meta;
use crate::resource::Resource;
use crate::scan;
use anyhow::Result;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

pub const WAYPOINT_RECORDING_ROOT: u32 = 0xc90d_1c34;
pub const WAYPOINT_NODE_STRUCT: u32 = 0xfc3d_bc38;
pub const WAYPOINT_ASSIST_STRUCT: u32 = 0x5806_38b6;

pub const CORRIDOR_SPLINE_ROOT: u32 = 0x25a6_2b77;
pub const CORRIDOR_SEGMENT_STRUCT: u32 = 0x255b_93d2;
pub const CORRIDOR_SLICE_STRUCT: u32 = 0x2990_0f1b;
pub const CORRIDOR_LINK_STRUCT: u32 = 0xe01c_7684;
pub const CORRIDOR_ENDPOINT_STRUCT: u32 = 0x95e8_31ff;

fn rf32(b: &[u8], o: usize) -> f32 {
    b.get(o..o + 4).map(|s| f32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0.0)
}
fn ru16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn ru32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn ri32(b: &[u8], o: usize) -> i32 {
    b.get(o..o + 4).map(|s| i32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn ru64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}
fn rvec3(b: &[u8], o: usize) -> [f32; 3] {
    [rf32(b, o), rf32(b, o + 4), rf32(b, o + 8)]
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn bbox_of<I: Iterator<Item = [f32; 3]>>(pts: I) -> Option<([f32; 3], [f32; 3])> {
    let mut mn = [f32::INFINITY; 3];
    let mut mx = [f32::NEG_INFINITY; 3];
    let mut any = false;
    for p in pts {
        if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
            continue;
        }
        any = true;
        for k in 0..3 {
            mn[k] = mn[k].min(p[k]);
            mx[k] = mx[k].max(p[k]);
        }
    }
    any.then_some((mn, mx))
}

/// Fast root-struct pre-check directly on the `0DRPz` system page before full `Meta::parse`.
pub fn root_struct_hash(sys: &[u8]) -> Option<u32> {
    if sys.len() < 0x50 || &sys[0x10..0x14] != b"0DRP" {
        return None;
    }
    let inst_ptr = (ru64(sys, 0x38) & 0x0fff_ffff) as usize;
    let n_insts = ru16(sys, 0x4c) as usize;
    let root_idx = ru32(sys, 0x20) as usize;
    let idx0 = if root_idx >= 1 && root_idx <= n_insts { root_idx - 1 } else { 0 };
    let off = inst_ptr.checked_add(idx0.checked_mul(16)?)?;
    if off + 4 > sys.len() {
        return None;
    }
    Some(ru32(sys, off))
}

// ============================================================================
// Waypoint Recordings (0xc90d1c34)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct WaypointNode {
    pub pos: [f32; 3],
    pub heading: f32,
    pub speed: f32,
    pub left_width: f32,
    pub right_width: f32,
    pub flags: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_a: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_b: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaypointAssist {
    pub pos: [f32; 3],
    pub heading: f32,
    pub flags: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaypointRecording {
    pub entry_id: String,
    pub route_flags: u32,
    pub waypoint_count: usize,
    pub length_m: f32,
    pub max_speed: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox_min: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox_max: Option<[f32; 3]>,
    pub waypoints: Vec<WaypointNode>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assist_points: Vec<WaypointAssist>,
}

/// Decode a `WAYPOINT_RECORDING_ROOT` (`0xc90d1c34`) `Meta` resource.
pub fn parse_waypoint_recording(entry_id: &str, meta: &Meta) -> Option<WaypointRecording> {
    let sys = &meta.r.sys;
    let &(_, rsz, roff) = meta.blocks.iter().find(|b| b.0 == WAYPOINT_RECORDING_ROOT && b.2 != usize::MAX)?;
    if rsz < 36 || roff + 36 > sys.len() {
        return None;
    }
    let route_flags = ru32(sys, roff + 0x20);

    let mut waypoints = Vec::new();
    for &(sh, bsz, boff) in &meta.blocks {
        if sh != WAYPOINT_NODE_STRUCT || boff == usize::MAX || boff + bsz as usize > sys.len() {
            continue;
        }
        let n = (bsz as usize) / 80;
        waypoints.reserve(n);
        for i in 0..n {
            let o = boff + i * 80;
            let la = ri32(sys, o + 0x34);
            let lb = ri32(sys, o + 0x38);
            waypoints.push(WaypointNode {
                pos: rvec3(sys, o),
                heading: rf32(sys, o + 0x10),
                speed: rf32(sys, o + 0x18),
                left_width: rf32(sys, o + 0x1c),
                right_width: rf32(sys, o + 0x20),
                flags: ru32(sys, o + 0x2c),
                link_a: (la >= 0).then_some(la),
                link_b: (lb >= 0).then_some(lb),
            });
        }
    }

    let mut assist_points = Vec::new();
    for &(sh, bsz, boff) in &meta.blocks {
        if sh != WAYPOINT_ASSIST_STRUCT || boff == usize::MAX || boff + bsz as usize > sys.len() {
            continue;
        }
        let n = (bsz as usize) / 48;
        assist_points.reserve(n);
        for i in 0..n {
            let o = boff + i * 48;
            assist_points.push(WaypointAssist {
                pos: rvec3(sys, o),
                heading: rf32(sys, o + 0x10),
                flags: ru32(sys, o + 0x1c),
            });
        }
    }

    let length_m: f32 = waypoints.windows(2).map(|w| dist3(w[0].pos, w[1].pos)).sum();
    let max_speed = waypoints.iter().map(|w| w.speed).fold(0.0f32, f32::max);
    let bb = bbox_of(waypoints.iter().map(|w| w.pos));

    Some(WaypointRecording {
        entry_id: entry_id.to_string(),
        route_flags,
        waypoint_count: waypoints.len(),
        length_m,
        max_speed,
        bbox_min: bb.map(|x| x.0),
        bbox_max: bb.map(|x| x.1),
        waypoints,
        assist_points,
    })
}

// ============================================================================
// Driving Corridor / Chase Splines (0x25a62b77)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct CorridorSlice {
    pub width: f32,
    pub left: [f32; 3],
    pub right: [f32; 3],
    pub center: [f32; 3],
    pub forward: [f32; 3],
}

#[derive(Debug, Clone, Serialize)]
pub struct CorridorEvent {
    pub kind_hash: String,
    pub name_hash: String,
    pub pos: [f32; 3],
    pub slice_start: i32,
    pub slice_end: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_limit: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CorridorSegment {
    pub name_hash: String,
    pub slice_count: usize,
    pub length_m: f32,
    pub min_width_m: f32,
    pub max_width_m: f32,
    pub slices: Vec<CorridorSlice>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<CorridorEvent>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CorridorEndpoint {
    pub segment_hash: String,
    pub slice_index: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CorridorLink {
    pub from: Vec<CorridorEndpoint>,
    pub to: Vec<CorridorEndpoint>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CorridorSpline {
    pub entry_id: String,
    pub closed: bool,
    pub segment_count: usize,
    pub total_slices: usize,
    pub total_events: usize,
    pub total_length_m: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox_min: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox_max: Option<[f32; 3]>,
    pub segments: Vec<CorridorSegment>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<CorridorLink>,
}

/// Read a `0x5c` (`atArray`: `{ u32 count, u32 cap, u64 pool_ptr }`) at `sys[off..]`.
fn read_array(meta: &Meta, off: usize) -> Option<(u32, usize, usize)> {
    let sys = &meta.r.sys;
    if off + 16 > sys.len() {
        return None;
    }
    let count = ru32(sys, off) as usize;
    let ptr = ru64(sys, off + 8);
    if count == 0 || ptr == 0 {
        return Some((0, 0, 0));
    }
    let (sh, data_off) = meta.ptr(ptr)?;
    Some((sh, data_off, count))
}

fn read_event_ptr(meta: &Meta, ptr: u64) -> Option<CorridorEvent> {
    let sys = &meta.r.sys;
    let (sh, off) = meta.ptr(ptr)?;
    if off + 0x34 > sys.len() {
        return None;
    }
    let speed_limit = if sh == 0xfba4_1772 && off + 0x44 <= sys.len() {
        Some(rf32(sys, off + 0x40))
    } else {
        None
    };
    Some(CorridorEvent {
        kind_hash: format!("{sh:08x}"),
        name_hash: format!("{:08x}", ru32(sys, off + 0x08)),
        pos: rvec3(sys, off + 0x10),
        slice_start: ri32(sys, off + 0x20),
        slice_end: ri32(sys, off + 0x30),
        speed_limit,
    })
}

/// Decode a `CORRIDOR_SPLINE_ROOT` (`0x25a62b77`) `Meta` resource.
pub fn parse_corridor_spline(entry_id: &str, meta: &Meta) -> Option<CorridorSpline> {
    let sys = &meta.r.sys;
    let &(_, rsz, roff) = meta.blocks.iter().find(|b| b.0 == CORRIDOR_SPLINE_ROOT && b.2 != usize::MAX)?;
    if rsz < 0x21 || roff + 0x21 > sys.len() {
        return None;
    }
    let closed = sys[roff + 0x20] != 0;

    let mut seg_offs: Vec<usize> = Vec::new();
    if let Some((CORRIDOR_SEGMENT_STRUCT, so, sc)) = read_array(meta, roff) {
        for i in 0..sc {
            if so + (i + 1) * 40 <= sys.len() {
                seg_offs.push(so + i * 40);
            }
        }
    } else {
        for &(sh, bsz, boff) in &meta.blocks {
            if sh == CORRIDOR_SEGMENT_STRUCT && boff != usize::MAX && boff + bsz as usize <= sys.len() {
                for i in 0..(bsz as usize) / 40 {
                    seg_offs.push(boff + i * 40);
                }
            }
        }
    }

    let mut segments = Vec::with_capacity(seg_offs.len());
    for so in seg_offs {
        let name_hash = format!("{:08x}", ru32(sys, so));
        let mut slices = Vec::new();
        if let Some((CORRIDOR_SLICE_STRUCT, sl_off, sl_cnt)) = read_array(meta, so + 0x08) {
            slices.reserve(sl_cnt);
            for i in 0..sl_cnt {
                let o = sl_off + i * 96;
                if o + 96 > sys.len() {
                    break;
                }
                slices.push(CorridorSlice {
                    width: rf32(sys, o),
                    left: rvec3(sys, o + 0x20),
                    right: rvec3(sys, o + 0x30),
                    center: rvec3(sys, o + 0x40),
                    forward: rvec3(sys, o + 0x50),
                });
            }
        }
        let mut events = Vec::new();
        if let Some((_, ev_off, ev_cnt)) = read_array(meta, so + 0x18) {
            for i in 0..ev_cnt {
                let o = ev_off + i * 8;
                if o + 8 > sys.len() {
                    break;
                }
                let p = ru64(sys, o);
                if let Some(ev) = read_event_ptr(meta, p) {
                    events.push(ev);
                }
            }
        }
        let length_m: f32 = slices.windows(2).map(|w| dist3(w[0].center, w[1].center)).sum();
        let min_width_m = slices.iter().map(|s| s.width).fold(f32::INFINITY, f32::min);
        let max_width_m = slices.iter().map(|s| s.width).fold(0.0f32, f32::max);
        segments.push(CorridorSegment {
            name_hash,
            slice_count: slices.len(),
            length_m,
            min_width_m: if min_width_m.is_finite() { min_width_m } else { 0.0 },
            max_width_m,
            slices,
            events,
        });
    }

    let mut links = Vec::new();
    if let Some((CORRIDOR_LINK_STRUCT, lo, lc)) = read_array(meta, roff + 0x10) {
        for i in 0..lc {
            let l_base = lo + i * 32;
            if l_base + 32 > sys.len() {
                break;
            }
            let parse_eps = |field_off: usize| -> Vec<CorridorEndpoint> {
                let Some((CORRIDOR_ENDPOINT_STRUCT, eo, ec)) = read_array(meta, l_base + field_off) else {
                    return Vec::new();
                };
                (0..ec)
                    .filter_map(|j| {
                        let o = eo + j * 8;
                        (o + 8 <= sys.len()).then(|| CorridorEndpoint {
                            segment_hash: format!("{:08x}", ru32(sys, o)),
                            slice_index: ru32(sys, o + 4),
                        })
                    })
                    .collect()
            };
            links.push(CorridorLink { from: parse_eps(0x00), to: parse_eps(0x10) });
        }
    }

    let total_slices: usize = segments.iter().map(|s| s.slice_count).sum();
    let total_events: usize = segments.iter().map(|s| s.events.len()).sum();
    let total_length_m: f32 = segments.iter().map(|s| s.length_m).sum();
    let bb = bbox_of(segments.iter().flat_map(|s| s.slices.iter().map(|sl| sl.center)));

    Some(CorridorSpline {
        entry_id: entry_id.to_string(),
        closed,
        segment_count: segments.len(),
        total_slices,
        total_events,
        total_length_m,
        bbox_min: bb.map(|x| x.0),
        bbox_max: bb.map(|x| x.1),
        segments,
        links,
    })
}

// ============================================================================
// Archive-level extraction + GeoJSON export
// ============================================================================

#[derive(Debug, Clone, Default, Serialize)]
pub struct RecordingsSummary {
    pub waypoint_recordings: usize,
    pub total_waypoints: usize,
    pub total_assist_points: usize,
    pub total_waypoint_length_m: f64,
    pub corridor_splines: usize,
    pub corridor_segments: usize,
    pub corridor_slices: usize,
    pub corridor_events: usize,
    pub corridor_links: usize,
    pub total_corridor_length_m: f64,
    pub event_kind_counts: BTreeMap<String, usize>,
}

/// Build a GeoJSON `FeatureCollection` containing waypoint recording `LineString`s,
/// corridor racing-line `LineString`s, corridor road-ribbon `Polygon`s (left+right curbs),
/// and corridor event `Point` markers.
pub fn to_geojson(waypoints: &[WaypointRecording], corridors: &[CorridorSpline]) -> Value {
    let mut features = Vec::with_capacity(waypoints.len() + corridors.len() * 3);

    for w in waypoints {
        if w.waypoints.len() < 2 {
            continue;
        }
        let coords: Vec<[f32; 3]> = w.waypoints.iter().map(|p| p.pos).collect();
        features.push(json!({
            "type": "Feature",
            "geometry": { "type": "LineString", "coordinates": coords },
            "properties": {
                "kind": "waypoint_recording",
                "entry_id": w.entry_id,
                "route_flags": w.route_flags,
                "waypoints": w.waypoint_count,
                "length_m": w.length_m,
                "max_speed": w.max_speed,
            }
        }));
    }

    for c in corridors {
        for seg in &c.segments {
            if seg.slices.len() >= 2 {
                let center: Vec<[f32; 3]> = seg.slices.iter().map(|s| s.center).collect();
                features.push(json!({
                    "type": "Feature",
                    "geometry": { "type": "LineString", "coordinates": center },
                    "properties": {
                        "kind": "corridor_centerline",
                        "entry_id": c.entry_id,
                        "segment": seg.name_hash,
                        "slices": seg.slice_count,
                        "length_m": seg.length_m,
                        "min_width_m": seg.min_width_m,
                        "max_width_m": seg.max_width_m,
                        "closed": c.closed,
                    }
                }));
                let mut ring: Vec<[f32; 3]> = Vec::with_capacity(seg.slices.len() * 2 + 1);
                ring.extend(seg.slices.iter().map(|s| s.left));
                ring.extend(seg.slices.iter().rev().map(|s| s.right));
                ring.push(seg.slices[0].left);
                features.push(json!({
                    "type": "Feature",
                    "geometry": { "type": "Polygon", "coordinates": [ring] },
                    "properties": {
                        "kind": "corridor_ribbon",
                        "entry_id": c.entry_id,
                        "segment": seg.name_hash,
                        "slices": seg.slice_count,
                    }
                }));
            }
            for ev in &seg.events {
                features.push(json!({
                    "type": "Feature",
                    "geometry": { "type": "Point", "coordinates": ev.pos },
                    "properties": {
                        "kind": "corridor_event",
                        "entry_id": c.entry_id,
                        "segment": seg.name_hash,
                        "event_kind": ev.kind_hash,
                        "name_hash": ev.name_hash,
                        "slice_start": ev.slice_start,
                        "slice_end": ev.slice_end,
                        "speed_limit": ev.speed_limit,
                    }
                }));
            }
        }
    }

    json!({
        "type": "FeatureCollection",
        "features": features,
    })
}

/// Extract all waypoint recordings (`0xc90d1c34`) and driving corridor splines (`0x25a62b77`)
/// from an indexed archive (`data.rpf` or `pack/story000/story000.rpf`).
pub fn extract_from_archive(work: &Path, archive: &ArchiveInfo) -> Result<(RecordingsSummary, Vec<WaypointRecording>, Vec<CorridorSpline>)> {
    let idx_path = work.join("index").join(format!("{}.json", crate::game::index_stem(&archive.id)));
    let ix: scan::ArchiveIndex = serde_json::from_slice(&std::fs::read(&idx_path)?)?;
    let res7a: Vec<&scan::Entry> = ix.entries.iter().filter(|e| e.kind == Kind::Resource && e.sub == "7a").collect();

    enum Decoded {
        Waypoint(WaypointRecording),
        Corridor(CorridorSpline),
    }

    let decoded: Vec<Decoded> = res7a
        .par_iter()
        .filter_map(|e| {
            let res = Resource::load(&archive.path, e).ok()?;
            let rh = root_struct_hash(&res.sys)?;
            if rh != WAYPOINT_RECORDING_ROOT && rh != CORRIDOR_SPLINE_ROOT {
                return None;
            }
            let meta = Meta::parse(&res)?;
            if rh == WAYPOINT_RECORDING_ROOT {
                parse_waypoint_recording(&e.id, &meta).map(Decoded::Waypoint)
            } else {
                parse_corridor_spline(&e.id, &meta).map(Decoded::Corridor)
            }
        })
        .collect();

    let mut waypoints = Vec::new();
    let mut corridors = Vec::new();
    for d in decoded {
        match d {
            Decoded::Waypoint(w) => waypoints.push(w),
            Decoded::Corridor(c) => corridors.push(c),
        }
    }
    waypoints.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));
    corridors.sort_by(|a, b| a.entry_id.cmp(&b.entry_id));

    let mut summary = RecordingsSummary::default();
    summary.waypoint_recordings = waypoints.len();
    for w in &waypoints {
        summary.total_waypoints += w.waypoint_count;
        summary.total_assist_points += w.assist_points.len();
        summary.total_waypoint_length_m += w.length_m as f64;
    }
    summary.corridor_splines = corridors.len();
    for c in &corridors {
        summary.corridor_segments += c.segment_count;
        summary.corridor_slices += c.total_slices;
        summary.corridor_events += c.total_events;
        summary.corridor_links += c.links.len();
        summary.total_corridor_length_m += c.total_length_m as f64;
        for seg in &c.segments {
            for ev in &seg.events {
                *summary.event_kind_counts.entry(ev.kind_hash.clone()).or_insert(0) += 1;
            }
        }
    }

    Ok((summary, waypoints, corridors))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn put_f32(b: &mut [u8], o: usize, v: f32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u32(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_i32(b: &mut [u8], o: usize, v: i32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_arr(b: &mut [u8], o: usize, blk_1based: u64, byte_off: u64, count: u32) {
        let ptr = (byte_off << 20) | blk_1based;
        b[o..o + 4].copy_from_slice(&count.to_le_bytes());
        b[o + 4..o + 8].copy_from_slice(&count.to_le_bytes());
        b[o + 8..o + 16].copy_from_slice(&ptr.to_le_bytes());
    }
    fn put_vec3(b: &mut [u8], o: usize, v: [f32; 3]) {
        put_f32(b, o, v[0]);
        put_f32(b, o + 4, v[1]);
        put_f32(b, o + 8, v[2]);
    }

    fn synthetic_meta(blocks_in: Vec<(u32, Vec<u8>)>) -> (Resource, Vec<(u32, u32, usize)>) {
        let mut sys = Vec::new();
        let mut blocks = Vec::new();
        for (sh, data) in blocks_in {
            let off = sys.len();
            let sz = data.len() as u32;
            sys.extend_from_slice(&data);
            blocks.push((sh, sz, off));
        }
        let r = Resource { sys, gfx: Vec::new(), gfx_base: 0 };
        (r, blocks)
    }

    #[test]
    fn decodes_synthetic_waypoint_recording_and_geojson() {
        let mut root = vec![0u8; 40];
        put_u32(&mut root, 0x20, 0x3);
        let mut nodes = vec![0u8; 160];
        put_vec3(&mut nodes, 0, [0.0, 0.0, 1.0]);
        put_f32(&mut nodes, 0x10, 1.57);
        put_f32(&mut nodes, 0x18, 4.5);
        put_f32(&mut nodes, 0x1c, 2.0);
        put_f32(&mut nodes, 0x20, 2.5);
        put_u32(&mut nodes, 0x2c, 0x10);
        put_i32(&mut nodes, 0x34, -1);
        put_i32(&mut nodes, 0x38, 1);

        put_vec3(&mut nodes, 80, [10.0, 0.0, 1.0]);
        put_f32(&mut nodes, 80 + 0x18, 6.0);
        put_i32(&mut nodes, 80 + 0x34, -1);
        put_i32(&mut nodes, 80 + 0x38, -1);

        let mut assist = vec![0u8; 48];
        put_vec3(&mut assist, 0, [5.0, 1.0, 1.0]);
        put_u32(&mut assist, 0x1c, 1);

        let (r, blocks) = synthetic_meta(vec![
            (WAYPOINT_RECORDING_ROOT, root),
            (WAYPOINT_NODE_STRUCT, nodes),
            (WAYPOINT_ASSIST_STRUCT, assist),
        ]);
        let meta = Meta { r: &r, structs: HashMap::new(), blocks, pso: false };

        let wpr = parse_waypoint_recording("data.rpf@1000", &meta).unwrap();
        assert_eq!(wpr.route_flags, 3);
        assert_eq!(wpr.waypoint_count, 2);
        assert!((wpr.length_m - 10.0).abs() < 1e-4);
        assert!((wpr.max_speed - 6.0).abs() < 1e-4);
        assert_eq!(wpr.waypoints[0].link_a, None);
        assert_eq!(wpr.waypoints[0].link_b, Some(1));
        assert_eq!(wpr.assist_points.len(), 1);

        let gj = to_geojson(&[wpr], &[]);
        assert_eq!(gj["features"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn decodes_synthetic_corridor_spline_links_events_and_geojson() {
        let mut slices = vec![0u8; 192];
        put_f32(&mut slices, 0, 12.0);
        put_vec3(&mut slices, 0x20, [0.0, 6.0, 2.0]);
        put_vec3(&mut slices, 0x30, [0.0, -6.0, 2.0]);
        put_vec3(&mut slices, 0x40, [0.0, 0.0, 2.0]);
        put_vec3(&mut slices, 0x50, [1.0, 0.0, 0.0]);

        put_f32(&mut slices, 96, 14.0);
        put_vec3(&mut slices, 96 + 0x20, [20.0, 7.0, 2.0]);
        put_vec3(&mut slices, 96 + 0x30, [20.0, -7.0, 2.0]);
        put_vec3(&mut slices, 96 + 0x40, [20.0, 0.0, 2.0]);
        put_vec3(&mut slices, 96 + 0x50, [1.0, 0.0, 0.0]);

        let mut evt = vec![0u8; 80];
        put_u32(&mut evt, 0x08, 0xaaaa_0001);
        put_vec3(&mut evt, 0x10, [10.0, 0.0, 2.0]);
        put_i32(&mut evt, 0x20, 0);
        put_i32(&mut evt, 0x30, 1);
        put_f32(&mut evt, 0x40, 15.0);

        let evt_ptrs = 2u64.to_le_bytes().to_vec();

        let mut seg = vec![0u8; 40];
        put_u32(&mut seg, 0, 0x27eb_33d7);
        put_arr(&mut seg, 0x08, 1, 0, 2);
        put_arr(&mut seg, 0x18, 3, 0, 1);

        let mut eps = vec![0u8; 16];
        put_u32(&mut eps, 0, 0x27eb_33d7);
        put_u32(&mut eps, 4, 1);
        put_u32(&mut eps, 8, 0x27eb_33d7);
        put_u32(&mut eps, 12, 0);

        let mut link = vec![0u8; 32];
        put_arr(&mut link, 0x00, 5, 0, 1);
        put_arr(&mut link, 0x10, 5, 8, 1);

        let mut root = vec![0u8; 40];
        put_arr(&mut root, 0x00, 4, 0, 1);
        put_arr(&mut root, 0x10, 6, 0, 1);
        root[0x20] = 1;

        let (r, blocks) = synthetic_meta(vec![
            (CORRIDOR_SLICE_STRUCT, slices),
            (0xfba4_1772, evt),
            (0x07, evt_ptrs),
            (CORRIDOR_SEGMENT_STRUCT, seg),
            (CORRIDOR_ENDPOINT_STRUCT, eps),
            (CORRIDOR_LINK_STRUCT, link),
            (CORRIDOR_SPLINE_ROOT, root),
        ]);
        let meta = Meta { r: &r, structs: HashMap::new(), blocks, pso: false };

        let cor = parse_corridor_spline("story000.rpf@2000", &meta).unwrap();
        assert!(cor.closed);
        assert_eq!(cor.segment_count, 1);
        assert_eq!(cor.total_slices, 2);
        assert_eq!(cor.total_events, 1);
        assert!((cor.total_length_m - 20.0).abs() < 1e-4);
        assert_eq!(cor.segments[0].events[0].speed_limit, Some(15.0));
        assert_eq!(cor.links.len(), 1);
        assert_eq!(cor.links[0].from[0].slice_index, 1);
        assert_eq!(cor.links[0].to[0].slice_index, 0);

        let gj = to_geojson(&[], &[cor]);
        assert_eq!(gj["features"].as_array().unwrap().len(), 3);
    }
}
