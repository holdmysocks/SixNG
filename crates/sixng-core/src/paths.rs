//! Road / path-node graph (GTA V `nodes*.ynd` equivalent), stored as two
//! self-describing meta resources in `levels.rpf`:
//!
//! ```text
//! node file: 0c69a100 (60 B) x 63,808
//!   +0x00 a2a107f9 node (52 B): +0x00 vec3 position, +0x0C u64 flags,
//!         +0x14 06267d2f own address {u16 area, u16 index}, +0x18 / +0x1C
//!         two more addresses, +0x20 u32 street-name hash, +0x24 f16 speed
//!         limit (m/s: 4.47 / 13.4 / 17.9 / 22.35 = 10 / 30 / 40 / 50 mph),
//!         +0x26 i16, +0x28 u16, +0x2A..+0x30 u8 x6
//!   +0x34 address, +0x38 u32 index of the node's first link
//! link file: 0f2da4c2 (20 B) x 145,518
//!   +0x00 target address {u16 area, u16 index}, +0x04 u16 length (m),
//!   +0x06 u8 lanes to target, +0x07 u8 lanes from target, +0x08 u8,
//!   +0x0A u16, +0x0C u32 flags, +0x10 u16
//! ```
//! A node's links are `links[first .. next node's first]`.
use crate::meta7a::Meta;
use crate::resource::Resource;
use serde::Serialize;

pub const NODE: u32 = 0x0c69_a100;
pub const LINK: u32 = 0x0f2d_a4c2;
/// Per-region full-resolution path file (`CPathRegion`, 104 B; 784 files in `levels.rpf`).
pub const REGION: u32 = 0x0fc3_6cb7;
pub const REGION_NODE: u32 = 0xa2a1_07f9;
pub const REGION_LINK: u32 = 0x7177_e247;
pub const ROAD_BOUNDARY: u32 = 0x36f1_da61;
pub const VIRTUAL_JUNCTION: u32 = 0x9799_6dff;
pub const SPAWN_LINK: u32 = 0xba3e_78e9;
/// Junction list entries (no GTA V `.ynd` equivalent; own file).
pub const JUNCTION: u32 = 0xeba8_aebb;
/// Corridor / GPS shortcut chain entries (`527ce554`, 24 B; own file, root `be1b26a5`).
pub const CORRIDOR: u32 = 0x527c_e554;
/// Rail / transit track network (`79c42c7c`: tracks `0bd917c5`, junctions `a5db1937`, stops `f07e2f7d`).
pub const RAIL_NETWORK: u32 = 0x79c4_2c7c;
pub const RAIL_TRACK: u32 = 0x0bd9_17c5;
pub const RAIL_JUNCTION: u32 = 0xa5db_1937;
pub const RAIL_STOP: u32 = 0xf07e_2f7d;
/// Companion rail station / platform descriptor list (`a9dd583f`, entries `27be6fdc`, 64 B).
pub const RAIL_STATION_LIST: u32 = 0xa9dd_583f;
pub const RAIL_STATION: u32 = 0x27be_6fdc;

/// Node flag names (bitset `Flags` at +0x0C, enum `0b354003`, 51 bits).
/// Recovered from the enum's own value hashes (case-sensitive joaat of
/// `PNF_<CamelCase>`); `None` = hash not recovered.
/// Note: bit 8 (`fd4f0d11`) is set on the exact 63,806 region nodes promoted
/// into the global GPS/LOD node file (`0c69a100`).
pub const NODE_FLAGS: [Option<&str>; 51] = [
    Some("NoGps"), Some("SlipJunction"), Some("SplitJunction"), Some("WaterNode"), Some("Junction"), Some("InTunnel"), Some("GpsOnly"), Some("SlipLane"),
    None, Some("LowBridge"), Some("River"), None, Some("NoThroughGps"), Some("RiverCrossing"), Some("Bridge"), None,
    None, Some("HighwaySlipRoad"), Some("IsInInterior"), Some("TrainStation"), None, Some("BarrierAhead"), Some("HighwayExitRoad"), Some("HasBikeLane"),
    Some("IsRaceTrack"), Some("AvoidGps"), Some("NoBigVehicles"), Some("SmallWorkVehicles"), Some("GiveWay"), Some("Stop"), Some("Yield"), Some("FakeJunction"),
    Some("Crossing"), None, Some("RailwayCrossing"), Some("Roundabout"), None, Some("DrawBridge"), Some("AirportTaxi"), Some("AirportRunway"),
    Some("StayInLane"), Some("Elevated"), Some("RoadCrossing"), Some("ManualBarrier"), None, None, Some("HideGPS"), None,
    None, None, Some("UndergroundCarPark"),
];

/// Link flags (enum `c2804a82`, 11 bits). Bits 0, 2, 3, 4, 5 are the game's
/// names (case-sensitive joaat of `PNLF_<Name>`); bits 6 and 10 are inferred
/// (`[...]`); the rest are unnamed.
pub const LINK_FLAGS: [&str; 11] = [
    "GpsCanGoBothWays", "bit1", "ShortCut", "LeadsToDeadEnd", "LeadsFromDeadEnd",
    "SingleTrack", "[no ambient traffic?]", "bit7", "bit8", "bit9", "[two-way road]",
];

/// Road class enum (`391d8bab` at node +0x2B, 14 values). Recovered from
/// case-sensitive joaat of `RC_<Name>`; `None` = hash not recovered.
pub const ROAD_CLASSES: [Option<&str>; 14] = [
    Some("Highway"), Some("Expressway"), Some("A"), Some("B"), Some("C"), Some("Offroad"), Some("Alleyway"),
    Some("Private"), Some("Restricted"), Some("Service"), Some("CarPark"), Some("TrainTrack"), Some("BikeLane"), None,
];

/// Node surface-grip / handling enum (`0fe27c12` at node +0x2A, 8 values).
pub const NODE_GRIPS: [&str; 8] = [
    "Default", "OnRoadHighGrip", "OnRoadLowGrip", "OffroadHighGrip",
    "OffroadMediumGrip", "OffroadLowGrip", "OffroadVeryLowGrip", "StuntHighGrip",
];

/// Road boundary segment flags (enum `6acbab99` on `36f1da61`, 5 bits, `BF_*`).
pub const BOUNDARY_FLAGS: [&str; 5] = ["Hard", "Soft", "Entrance", "Water", "LowKerb"];

pub fn road_class_name(rc: u8) -> Option<&'static str> {
    ROAD_CLASSES.get(rc as usize).copied().flatten()
}

pub fn grip_name(kind: u8) -> Option<&'static str> {
    NODE_GRIPS.get(kind as usize).copied()
}

pub fn boundary_flag_names(f: u32) -> Vec<String> {
    (0..5).filter(|b| f >> b & 1 == 1).map(|b| BOUNDARY_FLAGS[b].to_string()).collect()
}

pub fn link_flag_names(f: u32) -> Vec<String> {
    (0..11).filter(|b| f >> b & 1 == 1).map(|b| LINK_FLAGS[b].to_string()).collect()
}

pub fn node_flag_names(f: u64) -> Vec<String> {
    (0..51).filter(|b| f >> b & 1 == 1).map(|b| NODE_FLAGS[b].map(|s| s.to_string()).unwrap_or_else(|| format!("bit{b}"))).collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct Node {
    /// RAGE world space, Z-up, metres.
    pub p: [f32; 3],
    /// {area, index} address the links refer to.
    pub address: [u16; 2],
    /// Speed limit, m/s (half float at +0x24).
    pub speed: f32,
    /// Street hash (0 = none): joaat of the lower-case location key;
    /// `sixng annotate` adds the key, label and text (`gamenames`).
    pub street: String,
    pub flags: String,
    /// Named node flags (`PNF_` names without the prefix; `bitN` = unnamed).
    pub flag_names: Vec<String>,
    /// Spatial {area, index} key at +0x18; junctions refer to nodes by it.
    pub key: [u16; 2],
    /// Enum at +0x2A (`0fe27c12`, 8 values): surface grip / handling class.
    pub kind: u8,
    /// Named grip class (`0fe27c12`) where valid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind_name: Option<&'static str>,
    /// Enum at +0x2B (`391d8bab`, 14 values, `RC_*`): 0 Highway, 1 Expressway,
    /// 2 A, 3 B, 4 C, 5 Offroad, 6 Alleyway, 7 Private, 8 Restricted,
    /// 9 Service, 10 CarPark, 11 TrainTrack, 12 BikeLane.
    pub road_class: u8,
    /// Named road class (`RC_` prefix dropped) where recovered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub road_class_name: Option<&'static str>,
    /// `NumLinks` (+0x2C) and `Density` (+0x2D, 0-15).
    pub num_links: u8,
    pub density: u8,
    /// u8 x6 at +0x2A (raw).
    pub bytes: String,
    #[serde(skip)]
    pub first_link: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Link {
    pub from: usize,
    pub to: usize,
    pub length: u16,
    pub lanes_to: u8,
    pub lanes_from: u8,
    /// `Flags` bitset at +0x0C (enum `c2804a82`, 11 bits). See `LINK_FLAGS`.
    pub flags: u32,
    /// Flag names: game names (`PNLF_` prefix dropped) where recovered,
    /// otherwise an inferred label in brackets or `bitN`.
    pub flag_names: Vec<String>,
    /// Raw 20 bytes for the undecoded fields.
    pub raw: String,
}

fn f16(h: u16) -> f32 {
    let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = ((h >> 10) & 0x1F) as i32;
    let m = (h & 0x3FF) as f32;
    s * match e {
        0 => m / 1024.0 * 2f32.powi(-14),
        31 => f32::INFINITY,
        _ => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn nodes(r: &Resource) -> Vec<Node> {
    let Some(m) = Meta::parse(r) else { return vec![] };
    m.objects(NODE)
        .into_iter()
        .map(|o| Node {
            p: [r.f32(o), r.f32(o + 4), r.f32(o + 8)],
            address: [r.u16(o + 0x14), r.u16(o + 0x16)],
            speed: f16(r.u16(o + 0x24)),
            street: format!("{:08x}", r.u32(o + 0x20)),
            flags: format!("{:016x}", r.u64(o + 0x0C)),
            flag_names: node_flag_names(r.u64(o + 0x0C)),
            key: [r.u16(o + 0x18), r.u16(o + 0x1A)],
            kind: r.sys[o + 0x2A],
            kind_name: grip_name(r.sys[o + 0x2A]),
            road_class: r.sys[o + 0x2B],
            road_class_name: road_class_name(r.sys[o + 0x2B]),
            num_links: r.sys[o + 0x2C],
            density: r.sys[o + 0x2D],
            bytes: hex(&r.sys[o + 0x2A..o + 0x30]),
            first_link: r.u32(o + 0x38),
        })
        .collect()
}

/// Raw link records (20 bytes each).
pub fn link_records(r: &Resource) -> Vec<Vec<u8>> {
    let Some(m) = Meta::parse(r) else { return vec![] };
    m.objects(LINK).into_iter().map(|o| r.sys[o..o + 20].to_vec()).collect()
}

/// Resolve links: node i owns records[first_link(i) .. first_link(i + 1)].
pub fn links(nodes: &[Node], recs: &[Vec<u8>]) -> (Vec<Link>, usize) {
    let by: std::collections::HashMap<[u16; 2], usize> = nodes.iter().enumerate().map(|(i, n)| (n.address, i)).collect();
    let mut out = Vec::with_capacity(recs.len());
    let mut bad = 0;
    for (i, n) in nodes.iter().enumerate() {
        let s = n.first_link as usize;
        let e = nodes.get(i + 1).map(|x| x.first_link as usize).unwrap_or(recs.len());
        for rec in recs.get(s..e.min(recs.len())).unwrap_or(&[]) {
            let a = [u16::from_le_bytes([rec[0], rec[1]]), u16::from_le_bytes([rec[2], rec[3]])];
            match by.get(&a) {
                Some(&to) => out.push(Link { from: i, to, length: u16::from_le_bytes([rec[4], rec[5]]), lanes_to: rec[6], lanes_from: rec[7], flags: u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]), flag_names: link_flag_names(u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]])), raw: hex(rec) }),
                None => bad += 1,
            }
        }
    }
    (out, bad)
}

#[derive(Debug, Clone, Serialize)]
pub struct JunctionPath {
    /// Node index (into `nodes`) the turn path leads to.
    pub to: Option<usize>,
    /// vec3 at +0x90 / +0x9C: start and end of the path through the junction.
    pub start: [f32; 3],
    pub end: [f32; 3],
    /// `fPathLength` (+0x8C).
    pub length: f32,
    pub lane: u8,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entrance {
    /// Entrance node index (median 16 m from the junction node).
    pub node: Option<usize>,
    pub lane: u8,
    /// `bIsStop` / `bIsYield` (+0x47 / +0x48): almost never set; stop and
    /// give-way are node flags (`Stop`, `Yield`).
    pub stop: bool,
    #[serde(rename = "yield")]
    pub yield_: bool,
    pub paths: Vec<JunctionPath>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Phase {
    /// `fDuration`, seconds.
    pub duration: f32,
    /// Lights in this phase: (u64 hash at +0, `boxId` at +8).
    pub lights: Vec<(String, u8)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Junction {
    pub node: Option<usize>,
    pub entrances: Vec<Entrance>,
    /// Traffic-light phases (empty = unsignalised junction).
    pub phases: Vec<Phase>,
    /// i32 at +0x38 (-1 on most unsignalised junctions).
    pub u38: i32,
}

/// `t5c` array: {u32 count, u32 capacity, u64 pool ref}.
fn arr5c(m: &Meta, o: usize) -> (usize, usize) {
    let n = m.r.u32(o) as usize;
    match m.ptr(m.r.u64(o + 8)) {
        Some((_, p)) if n > 0 => (p, n),
        _ => (0, 0),
    }
}

/// Junctions (`eba8aebb`, 88 B): +0x00 node key, +0x08 entrances
/// (`abc0cc55`, 80 B: +0x08 turn paths `badd6def` 176 B, +0x18 node key,
/// +0x46 lane, +0x47 bIsStop, +0x48 bIsYield), +0x28 phases (`aef55528`,
/// 24 B: +0 fDuration, +0x08 lights `c47cb7b3` 16 B: u64 hash, u8 boxId).
pub fn junctions(r: &Resource, nodes: &[Node]) -> Vec<Junction> {
    let Some(m) = Meta::parse(r) else { return vec![] };
    let by: std::collections::HashMap<[u16; 2], usize> = nodes.iter().enumerate().map(|(i, n)| (n.key, i)).collect();
    let key = |o: usize| by.get(&[r.u16(o), r.u16(o + 2)]).copied();
    let v3 = |o: usize| [r.f32(o), r.f32(o + 4), r.f32(o + 8)];
    m.objects(JUNCTION)
        .into_iter()
        .map(|o| {
            let (p, n) = arr5c(&m, o + 8);
            let entrances = (0..n)
                .map(|k| {
                    let e = p + 80 * k;
                    let (pp, pn) = arr5c(&m, e + 8);
                    let paths = (0..pn)
                        .map(|t| {
                            let q = pp + 176 * t;
                            JunctionPath { to: key(q + 0x78), start: v3(q + 0x90), end: v3(q + 0x9C), length: r.f32(q + 0x8C), lane: r.sys[q + 0xA8] }
                        })
                        .collect();
                    Entrance { node: key(e + 0x18), lane: r.sys[e + 0x46], stop: r.sys[e + 0x47] != 0, yield_: r.sys[e + 0x48] != 0, paths }
                })
                .collect();
            let (q, nq) = arr5c(&m, o + 0x28);
            let phases = (0..nq)
                .map(|t| {
                    let ph = q + 24 * t;
                    let (cp, cn) = arr5c(&m, ph + 8);
                    Phase { duration: r.f32(ph), lights: (0..cn).map(|i| (format!("{:016x}", r.u64(cp + 16 * i)), r.sys[cp + 16 * i + 8])).collect() }
                })
                .collect();
            Junction { node: key(o), entrances, phases, u38: r.u32(o + 0x38) as i32 }
        })
        .collect()
}

/// `t52` array (`type = 82`): `{u64 pool_ref, u16 count, u16 capacity}`.
fn arr52(m: &Meta, o: usize) -> (usize, usize) {
    let n = m.r.u16(o + 8) as usize;
    match m.ptr(m.r.u64(o)) {
        Some((_, p)) if n > 0 => (p, n),
        _ => (0, 0),
    }
}

/// `t56` array (`type = 86`): `{u64 pool_ref, u32 count, u32 capacity}`.
fn arr56(m: &Meta, o: usize) -> (usize, usize) {
    let n = m.r.u32(o + 8) as usize;
    match m.ptr(m.r.u64(o)) {
        Some((_, p)) if n > 0 => (p, n),
        _ => (0, 0),
    }
}

/// Road corridor / GPS shortcut record (`527ce554`, 24 B, root `be1b26a5`).
///
/// Each entry summarises a directed chain of road links between two junction /
/// corridor endpoints:
/// - `+0x00` / `+0x04` (`296643d7`): packed `(node_idx << 16) | ((link_slot << 1) | 1)`
///   naming the first link (`start_node`, `start_link`) and the final link
///   (`end_node`, `end_link`, whose target is the destination endpoint).
/// - `+0x08` (`1f84da7c`): total corridor distance in metres.
/// - `+0x0C` (`04ae95ec`): mean `lanes_to` (clamped >= 1).
/// - `+0x10` (`d0203e3f`): mean speed limit (m/s, taken from each link's target node).
/// - `+0x14` (`12d3811c`): mean traffic density (0..15).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Corridor {
    pub start_node: u16,
    pub start_link: u16,
    pub end_node: u16,
    pub end_link: u16,
    pub distance: f32,
    pub lanes: f32,
    pub speed: f32,
    pub density: f32,
}

fn unpack_corridor_ref(v: u32) -> (u16, u16) {
    ((v >> 16) as u16, ((v & 0xFFFF) >> 1) as u16)
}

/// Read corridor / GPS shortcut records (`527ce554`, 24 B) from a meta resource.
pub fn corridors(r: &Resource) -> Vec<Corridor> {
    let Some(m) = Meta::parse(r) else { return vec![] };
    m.objects(CORRIDOR)
        .into_iter()
        .filter(|&o| o + 24 <= r.sys.len())
        .map(|o| {
            let (start_node, start_link) = unpack_corridor_ref(r.u32(o));
            let (end_node, end_link) = unpack_corridor_ref(r.u32(o + 4));
            Corridor {
                start_node,
                start_link,
                end_node,
                end_link,
                distance: r.f32(o + 8),
                lanes: r.f32(o + 12),
                speed: r.f32(o + 16),
                density: r.f32(o + 20),
            }
        })
        .collect()
}

/// Rail switch turn rule (`4d68fbe6`, 24 B) inside a [`RailJunction`].
#[derive(Debug, Clone, Serialize)]
pub struct RailSwitch {
    pub from_node: Option<usize>,
    pub to_node: Option<usize>,
    pub via_node: Option<usize>,
    pub flags: [bool; 3],
}

/// Rail / transit track junction (`a5db1937`, 64 B).
#[derive(Debug, Clone, Serialize)]
pub struct RailJunction {
    pub node: Option<usize>,
    pub p: [f32; 3],
    /// Indices into [`RailNetwork::tracks`].
    pub tracks: Vec<u32>,
    pub switches: Vec<RailSwitch>,
}

/// Rail / transit stop or station platform (`f07e2f7d` paired 1-to-1 with `27be6fdc`).
#[derive(Debug, Clone, Serialize)]
pub struct RailStop {
    /// Stop address `{area, index}` referenced by [`RailTrack::stops`].
    pub address: [u16; 2],
    /// Road-graph node index when the stop key coincides with a node (e.g. `TrainStation`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<usize>,
    pub p: [f32; 3],
    /// Unit track tangent direction at the platform (from companion `27be6fdc`, if loaded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<[f32; 3]>,
    /// Station / stop name hash (`ad8cd51d`, `"00000000"` if unnamed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_hash: Option<String>,
    /// Door-open / platform-side flags (`aef9852a`, `3ca5b63c`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door_flags: Option<[bool; 2]>,
    /// Platform forward / backward extents in metres (`2b88abd3`, `619ed61b`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_extents: Option<[f32; 2]>,
    /// Station class enum (`57701739`: 0 urban/metro/tram, 1 regional, 2 major/freight).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub station_type: Option<i32>,
}

/// Rail / transit track segment or closed loop (`0bd917c5`, 96 B).
#[derive(Debug, Clone, Serialize)]
pub struct RailTrack {
    pub start_node: Option<usize>,
    pub end_node: Option<usize>,
    pub start_step: Option<usize>,
    pub end_step: Option<usize>,
    pub start_pos: [f32; 3],
    pub end_pos: [f32; 3],
    pub distance: f32,
    pub is_loop: bool,
    /// Raw link-slot bytes (`+0x30`, `+0x31`) and remaining booleans (`+0x33..+0x36`).
    pub end_slots: [u8; 2],
    pub flags: [bool; 4],
    /// Indices into [`RailNetwork::stops`] attached to this track.
    pub stops: Vec<usize>,
    /// Ordered road-graph node indices walked from `start_node` through `start_step` to `end_node`.
    pub nodes: Vec<usize>,
}

/// Complete rail / tram / metro network decoded from `79c42c7c` (+ optional companion `a9dd583f`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct RailNetwork {
    pub tracks: Vec<RailTrack>,
    pub junctions: Vec<RailJunction>,
    pub stops: Vec<RailStop>,
}

fn rail_adjacency(nodes: &[Node], links: &[Link]) -> std::collections::HashMap<usize, Vec<usize>> {
    let mut adj: std::collections::HashMap<usize, Vec<usize>> = Default::default();
    for lk in links {
        if nodes.get(lk.from).is_some_and(|n| n.road_class == 11) {
            adj.entry(lk.from).or_default().push(lk.to);
        }
    }
    adj
}

fn walk_rail_track(
    start: Option<usize>,
    end: Option<usize>,
    first_step: Option<usize>,
    last_step: Option<usize>,
    adj: &std::collections::HashMap<usize, Vec<usize>>,
) -> Vec<usize> {
    let (Some(n0), Some(n1), Some(n2), Some(n3)) = (start, end, first_step, last_step) else {
        return vec![];
    };
    let mut path = vec![n0, n2];
    let (mut prev, mut cur) = (n0, n2);
    for _ in 0..4096 {
        if cur == n1 && path.len() > 2 {
            break;
        }
        let Some(nbrs) = adj.get(&cur) else { break };
        let cands: Vec<usize> = nbrs.iter().copied().filter(|&v| v != prev).collect();
        let next = if cands.len() == 1 {
            cands[0]
        } else if cur == n3 && cands.contains(&n1) {
            n1
        } else {
            break;
        };
        prev = cur;
        cur = next;
        path.push(cur);
    }
    path
}

/// Decode the rail / tram / metro track network (`79c42c7c`) and optional
/// companion station descriptor list (`a9dd583f`), resolving node keys and
/// walking track polylines through the road graph (`RC_TrainTrack`, class 11).
pub fn rail_network(net: &Resource, stations: Option<&Resource>, nodes: &[Node], links: &[Link]) -> RailNetwork {
    let Some(m) = Meta::parse(net) else { return RailNetwork::default() };
    let by_key: std::collections::HashMap<[u16; 2], usize> = nodes.iter().enumerate().map(|(i, n)| (n.key, i)).collect();
    let key_at = |r: &Resource, o: usize| by_key.get(&[r.u16(o), r.u16(o + 2)]).copied();
    let v3 = |r: &Resource, o: usize| [r.f32(o), r.f32(o + 4), r.f32(o + 8)];

    // Companion station descriptors (27be6fdc, 64 B), paired 1-to-1 with f07e2f7d.
    let st_extra: Vec<([f32; 3], [f32; 3], u32, [bool; 2], [f32; 2], i32)> = stations
        .and_then(|sr| {
            let sm = Meta::parse(sr)?;
            Some(
                sm.objects(RAIL_STATION)
                    .into_iter()
                    .filter(|&o| o + 64 <= sr.sys.len())
                    .map(|o| {
                        (
                            v3(sr, o),
                            v3(sr, o + 0x10),
                            sr.u32(o + 0x20),
                            [sr.sys[o + 0x24] != 0, sr.sys[o + 0x25] != 0],
                            [sr.f32(o + 0x28), sr.f32(o + 0x2C)],
                            sr.u32(o + 0x30) as i32,
                        )
                    })
                    .collect(),
            )
        })
        .unwrap_or_default();

    let mut stop_by_addr: std::collections::HashMap<[u16; 2], usize> = Default::default();
    let stops: Vec<RailStop> = m
        .objects(RAIL_STOP)
        .into_iter()
        .filter(|&o| o + 32 <= net.sys.len())
        .enumerate()
        .map(|(i, o)| {
            let address = [net.u16(o), net.u16(o + 2)];
            let p = v3(net, o + 0x10);
            stop_by_addr.insert(address, i);
            let extra = st_extra.get(i).filter(|e| {
                (e.0[0] - p[0]).abs() < 0.05 && (e.0[1] - p[1]).abs() < 0.05 && (e.0[2] - p[2]).abs() < 0.05
            });
            RailStop {
                address,
                node: by_key.get(&address).copied(),
                p,
                dir: extra.map(|e| e.1),
                name_hash: extra.map(|e| format!("{:08x}", e.2)),
                door_flags: extra.map(|e| e.3),
                platform_extents: extra.map(|e| e.4),
                station_type: extra.map(|e| e.5),
            }
        })
        .collect();

    let rail_adj = rail_adjacency(nodes, links);
    let tracks: Vec<RailTrack> = m
        .objects(RAIL_TRACK)
        .into_iter()
        .filter(|&o| o + 96 <= net.sys.len())
        .map(|o| {
            let start_node = key_at(net, o);
            let end_node = key_at(net, o + 4);
            let start_step = key_at(net, o + 8);
            let end_step = key_at(net, o + 12);
            let (sp, sn) = arr52(&m, o + 0x50);
            let track_stops = (0..sn)
                .filter_map(|k| {
                    let ao = sp + k * 4;
                    (ao + 4 <= net.sys.len()).then(|| [net.u16(ao), net.u16(ao + 2)]).and_then(|a| stop_by_addr.get(&a).copied())
                })
                .collect();
            let path = walk_rail_track(start_node, end_node, start_step, end_step, &rail_adj);
            RailTrack {
                start_node,
                end_node,
                start_step,
                end_step,
                start_pos: v3(net, o + 0x10),
                end_pos: v3(net, o + 0x20),
                distance: net.f32(o + 0x38),
                is_loop: net.sys[o + 0x32] != 0,
                end_slots: [net.sys[o + 0x30], net.sys[o + 0x31]],
                flags: [net.sys[o + 0x33] != 0, net.sys[o + 0x34] != 0, net.sys[o + 0x35] != 0, net.sys[o + 0x36] != 0],
                stops: track_stops,
                nodes: path,
            }
        })
        .collect();

    let junctions: Vec<RailJunction> = m
        .objects(RAIL_JUNCTION)
        .into_iter()
        .filter(|&o| o + 64 <= net.sys.len())
        .map(|o| {
            let (tp, tn) = arr52(&m, o + 0x20);
            let j_tracks = (0..tn).filter(|&k| tp + k * 4 + 4 <= net.sys.len()).map(|k| net.u32(tp + k * 4)).collect();
            let (sp, sn) = arr52(&m, o + 0x30);
            let switches = (0..sn)
                .filter(|&k| sp + k * 24 + 24 <= net.sys.len())
                .map(|k| {
                    let q = sp + k * 24;
                    RailSwitch {
                        from_node: key_at(net, q),
                        to_node: key_at(net, q + 8),
                        via_node: key_at(net, q + 12),
                        flags: [net.sys[q + 0x10] != 0, net.sys[q + 0x11] != 0, net.sys[q + 0x13] != 0],
                    }
                })
                .collect();
            RailJunction { node: key_at(net, o), p: v3(net, o + 0x10), tracks: j_tracks, switches }
        })
        .collect();

    RailNetwork { tracks, junctions, stops }
}

/// Full-resolution road node inside a per-region `CPathRegion` (`a2a107f9`, 52 B).
#[derive(Debug, Clone, Serialize)]
pub struct RegionNode {
    /// RAGE world space, Z-up, metres.
    pub p: [f32; 3],
    /// Own `{region, index}` address (`Address`, +0x14).
    pub address: [u16; 2],
    /// Corridor / junction endpoint addresses (`3374d50e` +0x18, `2522b86a` +0x1C).
    pub junction_a: [u16; 2],
    pub junction_b: [u16; 2],
    /// Street-name hash (`StreetName`, +0x20).
    pub street: String,
    /// Speed limit, m/s (`SpeedLimit`, f16 at +0x24).
    pub speed: f32,
    pub flags: String,
    pub flag_names: Vec<String>,
    /// True when bit 8 (`fd4f0d11`) is set: this node is promoted into the global GPS/LOD file (`0c69a100`).
    pub in_global_graph: bool,
    /// Distance along the road corridor in metres (`f10ed01e`, +0x28).
    pub corridor_dist: u16,
    /// Surface grip / handling enum (`0fe27c12`, +0x2A).
    pub kind: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind_name: Option<&'static str>,
    /// Road class enum (`391d8bab`, +0x2B).
    pub road_class: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub road_class_name: Option<&'static str>,
    pub num_links: u8,
    pub density: u8,
    pub group: u8,
}

/// Full-resolution road link inside a `CPathRegion` (`CPathNodeLink` `7177e247`, 32 B).
#[derive(Debug, Clone, Serialize)]
pub struct RegionLink {
    /// `SourceNode` (+0x00) and `OtherNode` (+0x04) `{region, index}` addresses.
    pub from: [u16; 2],
    pub to: [u16; 2],
    /// Lane width in metres (`LaneWidth`, +0x08).
    pub lane_width: f32,
    /// Median / central-reservation width in metres (`CentralReservationWidth`, +0x0C).
    pub central_reservation_width: f32,
    /// Lateral / camber offset (`941373af`, +0x10).
    pub offset_m: f32,
    pub flags: u32,
    pub flag_names: Vec<String>,
    /// Banking / cross-slope tilt byte (`Tilt`, +0x18).
    pub tilt: u8,
    pub lanes_to: u8,
    pub lanes_from: u8,
    /// Segment length in metres (`Distance`, +0x1C).
    pub distance: u8,
}

/// Road boundary / curb / guardrail / water-edge segment (`36f1da61`, 44 B).
#[derive(Debug, Clone, Serialize)]
pub struct RoadBoundary {
    pub start: [f32; 3],
    pub end: [f32; 3],
    pub inside_normal: [f32; 3],
    pub node: [u16; 2],
    pub flags: u32,
    pub flag_names: Vec<String>,
}

/// Virtual junction road-surface heightmap (`CPathVirtualJunction` `97996dff`, 24 B)
/// paired with its slice of `HeightSamples` (`u8`s linearly mapped to `[min_z, max_z]`).
#[derive(Debug, Clone, Serialize)]
pub struct VirtualJunction {
    pub node: [u16; 2],
    /// Fixed-point world XY origin (`MinX / 32`, `MinY / 32`, metres).
    pub min_x: f32,
    pub min_y: f32,
    /// Fixed-point world Z bounds (`df2cf7ff / 16`, `MaxZ / 16`, metres).
    pub min_z: f32,
    pub max_z: f32,
    pub cols: u8,
    pub rows: u8,
    pub sample_offset: u16,
    pub samples: Vec<u8>,
}

/// Ambient vehicle spawn link (`CSpawnLink` `ba3e78e9`, 52 B).
#[derive(Debug, Clone, Serialize)]
pub struct SpawnLink {
    pub from: [u16; 2],
    pub to: [u16; 2],
    pub pos: [f32; 3],
    pub dir: [f32; 3],
    /// Heading in radians (`LinkHeading`, +0x20).
    pub heading: f32,
    /// Link length in metres (`LinkLength`, +0x24).
    pub length: f32,
    pub num_lanes: u8,
    pub highway: bool,
    pub road_class: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub road_class_name: Option<&'static str>,
}

/// Decoded per-region path file (`CPathRegion` `0fc36cb7`, 104 B).
#[derive(Debug, Clone, Default, Serialize)]
pub struct PathRegion {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region_id: Option<u16>,
    pub has_tunnel: bool,
    pub has_train_track: bool,
    pub nodes: Vec<RegionNode>,
    pub links: Vec<RegionLink>,
    pub boundaries: Vec<RoadBoundary>,
    pub virtual_junctions: Vec<VirtualJunction>,
    pub spawn_links: Vec<SpawnLink>,
}

/// Decode one per-region `CPathRegion` (`0fc36cb7`) meta resource.
pub fn path_region(r: &Resource, file: String) -> Option<PathRegion> {
    let m = Meta::parse(r)?;
    let root = m.objects(REGION).into_iter().next()?;
    if root + 104 > r.sys.len() {
        return None;
    }
    let v3 = |o: usize| [r.f32(o), r.f32(o + 4), r.f32(o + 8)];
    let addr = |o: usize| [r.u16(o), r.u16(o + 2)];

    let (np, nn) = arr52(&m, root);
    let nodes: Vec<RegionNode> = (0..nn)
        .filter_map(|k| {
            let o = np + 52 * k;
            if o + 52 > r.sys.len() {
                return None;
            }
            let fl = r.u64(o + 0x0C);
            let kind = r.sys[o + 0x2A];
            let rc = r.sys[o + 0x2B];
            Some(RegionNode {
                p: v3(o),
                address: addr(o + 0x14),
                junction_a: addr(o + 0x18),
                junction_b: addr(o + 0x1C),
                street: format!("{:08x}", r.u32(o + 0x20)),
                speed: f16(r.u16(o + 0x24)),
                flags: format!("{fl:016x}"),
                flag_names: node_flag_names(fl),
                in_global_graph: (fl >> 8) & 1 == 1,
                corridor_dist: r.u16(o + 0x28),
                kind,
                kind_name: grip_name(kind),
                road_class: rc,
                road_class_name: road_class_name(rc),
                num_links: r.sys[o + 0x2C],
                density: r.sys[o + 0x2D],
                group: r.sys[o + 0x2F],
            })
        })
        .collect();

    let (lp, ln) = arr52(&m, root + 0x10);
    let links: Vec<RegionLink> = (0..ln)
        .filter_map(|k| {
            let o = lp + 32 * k;
            if o + 32 > r.sys.len() {
                return None;
            }
            let fl = r.u32(o + 0x14);
            Some(RegionLink {
                from: addr(o),
                to: addr(o + 4),
                lane_width: r.f32(o + 8),
                central_reservation_width: r.f32(o + 0x0C),
                offset_m: r.f32(o + 0x10),
                flags: fl,
                flag_names: link_flag_names(fl),
                tilt: r.sys[o + 0x18],
                lanes_to: r.sys[o + 0x1A],
                lanes_from: r.sys[o + 0x1B],
                distance: r.sys[o + 0x1C],
            })
        })
        .collect();

    let (hsp, hsn) = arr56(&m, root + 0x30);
    let height_samples = if hsn > 0 && hsp + hsn <= r.sys.len() { &r.sys[hsp..hsp + hsn] } else { &[] };

    let (vp, vn) = arr52(&m, root + 0x20);
    let virtual_junctions: Vec<VirtualJunction> = (0..vn)
        .filter_map(|k| {
            let o = vp + 24 * k;
            if o + 24 > r.sys.len() {
                return None;
            }
            let max_z = (r.u16(o + 4) as i16) as f32 / 16.0;
            let min_x = (r.u32(o + 8) as i32) as f32 / 32.0;
            let min_y = (r.u32(o + 0x0C) as i32) as f32 / 32.0;
            let min_z = (r.u16(o + 0x10) as i16) as f32 / 16.0;
            let sample_offset = r.u16(o + 0x12);
            let cols = r.sys[o + 0x14];
            let rows = r.sys[o + 0x15];
            let start = sample_offset as usize;
            let len = cols as usize * rows as usize;
            let samples = height_samples.get(start..start.saturating_add(len)).map(|s| s.to_vec()).unwrap_or_default();
            Some(VirtualJunction { node: addr(o), min_x, min_y, min_z, max_z, cols, rows, sample_offset, samples })
        })
        .collect();

    let (bp, bn) = arr52(&m, root + 0x40);
    let boundaries: Vec<RoadBoundary> = (0..bn)
        .filter_map(|k| {
            let o = bp + 44 * k;
            if o + 44 > r.sys.len() {
                return None;
            }
            let fl = r.u32(o + 0x28);
            Some(RoadBoundary {
                start: v3(o),
                end: v3(o + 0x0C),
                inside_normal: v3(o + 0x18),
                node: addr(o + 0x24),
                flags: fl,
                flag_names: boundary_flag_names(fl),
            })
        })
        .collect();

    let (sp, sn) = arr52(&m, root + 0x50);
    let spawn_links: Vec<SpawnLink> = (0..sn)
        .filter_map(|k| {
            let o = sp + 52 * k;
            if o + 52 > r.sys.len() {
                return None;
            }
            let rc = r.sys[o + 0x32];
            Some(SpawnLink {
                from: addr(o),
                to: addr(o + 4),
                pos: v3(o + 8),
                dir: v3(o + 0x14),
                heading: r.f32(o + 0x20),
                length: r.f32(o + 0x24),
                num_lanes: r.sys[o + 0x2E],
                highway: r.sys[o + 0x30] != 0,
                road_class: rc,
                road_class_name: road_class_name(rc),
            })
        })
        .collect();

    let region_id = nodes.first().map(|n| n.address[0]);
    Some(PathRegion {
        file,
        region_id,
        has_tunnel: r.sys[root + 0x60] != 0,
        has_train_track: r.sys[root + 0x61] != 0,
        nodes,
        links,
        boundaries,
        virtual_junctions,
        spawn_links,
    })
}

/// Connected tunnel extent extracted from `PNF_InTunnel` (bit 5) nodes across all `CPathRegion`s.
#[derive(Debug, Clone, Serialize)]
pub struct TunnelExtent {
    pub node_count: usize,
    pub span_m: f32,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub regions: Vec<u16>,
    pub road_classes: Vec<String>,
    pub streets: Vec<String>,
}

/// Extract connected tunnel extents across the stitched per-region road graph.
pub fn extract_tunnels(regions: &[PathRegion]) -> Vec<TunnelExtent> {
    let mut tun_nodes: std::collections::HashMap<[u16; 2], &RegionNode> = Default::default();
    let mut adj: std::collections::HashMap<[u16; 2], Vec<[u16; 2]>> = Default::default();
    for reg in regions {
        if !reg.has_tunnel {
            continue;
        }
        for n in &reg.nodes {
            if n.flag_names.iter().any(|f| f == "InTunnel") {
                tun_nodes.insert(n.address, n);
            }
        }
    }
    if tun_nodes.is_empty() {
        return vec![];
    }
    for reg in regions {
        for lk in &reg.links {
            if tun_nodes.contains_key(&lk.from) && tun_nodes.contains_key(&lk.to) {
                adj.entry(lk.from).or_default().push(lk.to);
                adj.entry(lk.to).or_default().push(lk.from);
            }
        }
    }
    let mut visited: std::collections::HashSet<[u16; 2]> = Default::default();
    let mut out = Vec::new();
    let mut keys: Vec<[u16; 2]> = tun_nodes.keys().copied().collect();
    keys.sort_unstable();
    for start in keys {
        if !visited.insert(start) {
            continue;
        }
        let mut stack = vec![start];
        let mut comp = Vec::new();
        while let Some(u) = stack.pop() {
            comp.push(u);
            if let Some(nbrs) = adj.get(&u) {
                for &v in nbrs {
                    if visited.insert(v) {
                        stack.push(v);
                    }
                }
            }
        }
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        let mut reg_set = std::collections::BTreeSet::new();
        let mut rc_set = std::collections::BTreeSet::new();
        let mut st_set = std::collections::BTreeSet::new();
        for addr in &comp {
            let n = tun_nodes[addr];
            for c in 0..3 {
                lo[c] = lo[c].min(n.p[c]);
                hi[c] = hi[c].max(n.p[c]);
            }
            reg_set.insert(addr[0]);
            rc_set.insert(n.road_class_name.map(|s| s.to_string()).unwrap_or_else(|| format!("class_{}", n.road_class)));
            if n.street != "00000000" {
                st_set.insert(n.street.clone());
            }
        }
        let span_m = ((hi[0] - lo[0]).hypot(hi[1] - lo[1]) * 10.0).round() / 10.0;
        out.push(TunnelExtent {
            node_count: comp.len(),
            span_m,
            bbox_min: lo,
            bbox_max: hi,
            regions: reg_set.into_iter().collect(),
            road_classes: rc_set.into_iter().collect(),
            streets: st_set.into_iter().collect(),
        });
    }
    out.sort_by(|a, b| b.node_count.cmp(&a.node_count).then_with(|| b.span_m.total_cmp(&a.span_m)));
    out
}

/// Drawbridge crossing cluster extracted from `PNF_DrawBridge` (bit 37) road & waterway gate nodes.
#[derive(Debug, Clone, Serialize)]
pub struct DrawBridgeExtent {
    pub road_gate_nodes: usize,
    pub water_gate_nodes: usize,
    pub span_m: f32,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deck_z_min: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deck_z_max: Option<f32>,
    pub regions: Vec<u16>,
    pub streets: Vec<String>,
}

/// Cluster `PNF_DrawBridge` gate nodes within `cluster_radius_m` (default 140 m) into
/// drawbridge crossings pairing elevated road approach gates with `WaterNode` channel gates.
pub fn extract_drawbridges(regions: &[PathRegion], cluster_radius_m: f32) -> Vec<DrawBridgeExtent> {
    let mut gates: Vec<&RegionNode> = Vec::new();
    for reg in regions {
        for n in &reg.nodes {
            if n.flag_names.iter().any(|f| f == "DrawBridge") {
                gates.push(n);
            }
        }
    }
    if gates.is_empty() {
        return vec![];
    }
    gates.sort_by_key(|n| n.address);
    let r2 = cluster_radius_m * cluster_radius_m;
    let mut visited = vec![false; gates.len()];
    let mut out = Vec::new();
    for i in 0..gates.len() {
        if visited[i] {
            continue;
        }
        visited[i] = true;
        let mut stack = vec![i];
        let mut comp = Vec::new();
        while let Some(u) = stack.pop() {
            comp.push(u);
            let pu = gates[u].p;
            for v in 0..gates.len() {
                if visited[v] {
                    continue;
                }
                let pv = gates[v].p;
                let dx = pu[0] - pv[0];
                let dy = pu[1] - pv[1];
                if dx * dx + dy * dy <= r2 {
                    visited[v] = true;
                    stack.push(v);
                }
            }
        }
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        let mut road_n = 0usize;
        let mut water_n = 0usize;
        let mut deck_lo = f32::INFINITY;
        let mut deck_hi = f32::NEG_INFINITY;
        let mut reg_set = std::collections::BTreeSet::new();
        let mut st_set = std::collections::BTreeSet::new();
        for idx in comp {
            let n = gates[idx];
            for c in 0..3 {
                lo[c] = lo[c].min(n.p[c]);
                hi[c] = hi[c].max(n.p[c]);
            }
            if n.flag_names.iter().any(|f| f == "WaterNode") {
                water_n += 1;
            } else {
                road_n += 1;
                deck_lo = deck_lo.min(n.p[2]);
                deck_hi = deck_hi.max(n.p[2]);
            }
            reg_set.insert(n.address[0]);
            if n.street != "00000000" {
                st_set.insert(n.street.clone());
            }
        }
        let span_m = ((hi[0] - lo[0]).hypot(hi[1] - lo[1]) * 10.0).round() / 10.0;
        out.push(DrawBridgeExtent {
            road_gate_nodes: road_n,
            water_gate_nodes: water_n,
            span_m,
            bbox_min: lo,
            bbox_max: hi,
            deck_z_min: (road_n > 0).then_some(deck_lo),
            deck_z_max: (road_n > 0).then_some(deck_hi),
            regions: reg_set.into_iter().collect(),
            streets: st_set.into_iter().collect(),
        });
    }
    out.sort_by(|a, b| (b.road_gate_nodes + b.water_gate_nodes).cmp(&(a.road_gate_nodes + a.water_gate_nodes)).then_with(|| b.span_m.total_cmp(&a.span_m)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joaat_cs(s: &str) -> u32 {
        let mut h: u32 = 0;
        for b in s.bytes() {
            h = h.wrapping_add(b as u32);
            h = h.wrapping_add(h << 10);
            h ^= h >> 6;
        }
        h = h.wrapping_add(h << 3);
        h ^= h >> 11;
        h.wrapping_add(h << 15)
    }

    #[test]
    fn recovered_flag_and_road_class_hashes_match_game_enums() {
        // Newly recovered PNF_ node flag bits (enum 0b354003)
        let expected_pnf: [(usize, &str, u32); 7] = [
            (31, "FakeJunction", 0xa8ae_3c99),
            (34, "RailwayCrossing", 0xa904_98c7),
            (35, "Roundabout", 0x0d72_a8f3),
            (37, "DrawBridge", 0xb8f3_b638),
            (40, "StayInLane", 0x012f_1f5c),
            (43, "ManualBarrier", 0xa31c_6795),
            (46, "HideGPS", 0xc4ca_c1ef),
        ];
        for (bit, name, hash) in expected_pnf {
            assert_eq!(NODE_FLAGS[bit], Some(name));
            assert_eq!(joaat_cs(&format!("PNF_{name}")), hash);
        }

        // Newly recovered PNLF_ link flag bit 5 (enum c2804a82)
        assert_eq!(joaat_cs("PNLF_SingleTrack"), 0x593c_7f2f);
        assert_eq!(LINK_FLAGS[5], "SingleTrack");

        // Recovered RC_ road classes (enum 391d8bab, 13 of 14)
        let expected_rc: [(u8, &str, u32); 13] = [
            (0, "Highway", 0x5f67_49f0),
            (1, "Expressway", 0x8bcc_3b8b),
            (2, "A", 0x8511_e9d4),
            (3, "B", 0x5302_85b6),
            (4, "C", 0x608d_20cb),
            (5, "Offroad", 0x12a1_cbda),
            (6, "Alleyway", 0xa994_7189),
            (7, "Private", 0x6cfe_9bc2),
            (8, "Restricted", 0x571a_9af9),
            (9, "Service", 0xeed4_7fd9),
            (10, "CarPark", 0xceb8_f5be),
            (11, "TrainTrack", 0xd236_65c1),
            (12, "BikeLane", 0x192c_83a2),
        ];
        for (idx, name, hash) in expected_rc {
            assert_eq!(road_class_name(idx), Some(name));
            assert_eq!(joaat_cs(&format!("RC_{name}")), hash);
        }

        // Road boundary BF_ flags (enum 6acbab99, 5 of 5)
        let expected_bf: [(usize, &str, u32); 5] = [
            (0, "Hard", 0xeaad_927d),
            (1, "Soft", 0x807b_4f70),
            (2, "Entrance", 0x79aa_426f),
            (3, "Water", 0x7108_ea54),
            (4, "LowKerb", 0x3eb4_07cc),
        ];
        for (bit, name, hash) in expected_bf {
            assert_eq!(BOUNDARY_FLAGS[bit], name);
            assert_eq!(joaat_cs(&format!("BF_{name}")), hash);
        }
        assert_eq!(boundary_flag_names(0b10101), vec!["Hard", "Entrance", "LowKerb"]);

        // Node grip classes (enum 0fe27c12, 8 of 8)
        let expected_grip: [(u8, &str, u32); 8] = [
            (0, "Default", 0x3c5f_e332),
            (1, "OnRoadHighGrip", 0xbb2c_ad0d),
            (2, "OnRoadLowGrip", 0x9d53_c622),
            (3, "OffroadHighGrip", 0xf80b_569e),
            (4, "OffroadMediumGrip", 0xaae0_89e5),
            (5, "OffroadLowGrip", 0xd16d_36d8),
            (6, "OffroadVeryLowGrip", 0x5dd6_8f05),
            (7, "StuntHighGrip", 0x7e5b_c5b0),
        ];
        for (idx, name, hash) in expected_grip {
            assert_eq!(grip_name(idx), Some(name));
            assert_eq!(joaat_cs(name), hash);
        }

        // Recovered CPathRegion / CPathNode / CPathNodeLink / CPathVirtualJunction / CSpawnLink hashes
        assert_eq!(joaat_cs("CPathRegion"), REGION);
        assert_eq!(joaat_cs("CPathNode"), REGION_NODE);
        assert_eq!(joaat_cs("CPathNodeLink"), REGION_LINK);
        assert_eq!(joaat_cs("CPathVirtualJunction"), VIRTUAL_JUNCTION);
        assert_eq!(joaat_cs("CSpawnLink"), SPAWN_LINK);
    }

    #[test]
    fn corridor_ref_unpacking() {
        // (node_idx << 16) | ((link_slot << 1) | 1)
        assert_eq!(unpack_corridor_ref((1234 << 16) | ((5 << 1) | 1)), (1234, 5));
        assert_eq!(unpack_corridor_ref((63807 << 16) | 1), (63807, 0));
    }

    #[test]
    fn extract_tunnels_and_drawbridges_group_correctly() {
        let mk_rnode = |reg: u16, idx: u16, p: [f32; 3], flags: &[&str]| RegionNode {
            p,
            address: [reg, idx],
            junction_a: [0, 0],
            junction_b: [0, 0],
            street: "deadbeef".into(),
            speed: 20.0,
            flags: String::new(),
            flag_names: flags.iter().map(|s| s.to_string()).collect(),
            in_global_graph: false,
            corridor_dist: 0,
            kind: 1,
            kind_name: Some("OnRoadHighGrip"),
            road_class: 0,
            road_class_name: Some("Highway"),
            num_links: 1,
            density: 1,
            group: 0,
        };
        let mk_rlink = |from: [u16; 2], to: [u16; 2]| RegionLink {
            from,
            to,
            lane_width: 4.0,
            central_reservation_width: 0.0,
            offset_m: 0.0,
            flags: 0,
            flag_names: vec![],
            tilt: 0,
            lanes_to: 1,
            lanes_from: 1,
            distance: 20,
        };
        let r1 = PathRegion {
            file: "reg1".into(),
            region_id: Some(10),
            has_tunnel: true,
            has_train_track: false,
            nodes: vec![
                mk_rnode(10, 0, [0.0, 0.0, -10.0], &["InTunnel"]),
                mk_rnode(10, 1, [100.0, 0.0, -20.0], &["InTunnel"]),
                mk_rnode(10, 2, [500.0, 500.0, 8.0], &["DrawBridge"]),
                mk_rnode(10, 3, [560.0, 500.0, 8.5], &["DrawBridge"]),
                mk_rnode(10, 4, [530.0, 470.0, 0.3], &["DrawBridge", "WaterNode"]),
            ],
            links: vec![mk_rlink([10, 0], [10, 1])],
            boundaries: vec![],
            virtual_junctions: vec![],
            spawn_links: vec![],
        };
        let tunnels = extract_tunnels(&[r1.clone()]);
        assert_eq!(tunnels.len(), 1);
        assert_eq!(tunnels[0].node_count, 2);
        assert_eq!(tunnels[0].span_m, 100.0);
        assert_eq!(tunnels[0].bbox_min[2], -20.0);
        assert_eq!(tunnels[0].bbox_max[2], -10.0);

        let dbs = extract_drawbridges(&[r1], 140.0);
        assert_eq!(dbs.len(), 1);
        assert_eq!(dbs[0].road_gate_nodes, 2);
        assert_eq!(dbs[0].water_gate_nodes, 1);
        assert_eq!(dbs[0].deck_z_min, Some(8.0));
        assert_eq!(dbs[0].deck_z_max, Some(8.5));
    }

    #[test]
    fn walk_rail_track_handles_branch_and_loop() {
        let mk_node = |i: u16| Node {
            p: [i as f32 * 10.0, 0.0, 0.0],
            address: [0, i],
            speed: 10.0,
            street: "00000000".into(),
            flags: "0000000000000001".into(),
            flag_names: vec!["NoGps".into()],
            key: [0, i],
            kind: 1,
            kind_name: Some("OnRoadHighGrip"),
            road_class: 11,
            road_class_name: Some("TrainTrack"),
            num_links: 2,
            density: 0,
            bytes: String::new(),
            first_link: 0,
        };
        let nodes = vec![mk_node(0), mk_node(1), mk_node(2), mk_node(3)];
        let mk_link = |from, to| Link { from, to, length: 10, lanes_to: 1, lanes_from: 1, flags: 0x40, flag_names: vec![], raw: String::new() };
        // Closed 4-node loop: 0 - 1 - 2 - 3 - 0
        let links = vec![
            mk_link(0, 1), mk_link(0, 3),
            mk_link(1, 0), mk_link(1, 2),
            mk_link(2, 1), mk_link(2, 3),
            mk_link(3, 2), mk_link(3, 0),
        ];
        let adj = rail_adjacency(&nodes, &links);
        assert_eq!(walk_rail_track(Some(0), Some(0), Some(1), Some(3), &adj), vec![0, 1, 2, 3, 0]);
        assert_eq!(walk_rail_track(Some(0), Some(2), Some(1), Some(1), &adj), vec![0, 1, 2]);
    }
}
