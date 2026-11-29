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
pub const NODE_FLAGS: [Option<&str>; 51] = [
    Some("NoGps"), Some("SlipJunction"), Some("SplitJunction"), Some("WaterNode"), Some("Junction"), Some("InTunnel"), Some("GpsOnly"), Some("SlipLane"),
    None, Some("LowBridge"), Some("River"), None, Some("NoThroughGps"), Some("RiverCrossing"), Some("Bridge"), None,
    None, Some("HighwaySlipRoad"), Some("IsInInterior"), Some("TrainStation"), None, Some("BarrierAhead"), Some("HighwayExitRoad"), Some("HasBikeLane"),
    Some("IsRaceTrack"), Some("AvoidGps"), Some("NoBigVehicles"), Some("SmallWorkVehicles"), Some("GiveWay"), Some("Stop"), Some("Yield"), None,
    Some("Crossing"), None, None, Some("Roundabout"), None, Some("DrawBridge"), Some("AirportTaxi"), Some("AirportRunway"),
    Some("StayInLane"), Some("Elevated"), Some("RoadCrossing"), Some("ManualBarrier"), None, None, None, None,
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
    Some("Highway"), Some("Expressway"), None, None, None, Some("Offroad"), Some("Alleyway"),
    Some("Private"), Some("Restricted"), Some("Service"), Some("CarPark"), Some("TrainTrack"), Some("BikeLane"), None,
];

pub fn road_class_name(rc: u8) -> Option<&'static str> {
    ROAD_CLASSES.get(rc as usize).copied().flatten()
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
    /// Enum at +0x2A (`0fe27c12`, 8 values, value 0 named "Default"): 1 on most roads.
    pub kind: u8,
    /// Enum at +0x2B (`391d8bab`, 14 values, `RC_*`): 0 Highway, 1 Expressway,
    /// 5 Offroad, 6 Alleyway, 7 Private, 8 Restricted, 9 Service, 10 CarPark,
    /// 11 TrainTrack, 12 BikeLane.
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
        assert_eq!(joaat_cs("PNF_Roundabout"), 0x0d72_a8f3);
        assert_eq!(joaat_cs("PNF_DrawBridge"), 0xb8f3_b638);
        assert_eq!(joaat_cs("PNF_StayInLane"), 0x012f_1f5c);
        assert_eq!(joaat_cs("PNF_ManualBarrier"), 0xa31c_6795);
        assert_eq!(NODE_FLAGS[35], Some("Roundabout"));
        assert_eq!(NODE_FLAGS[37], Some("DrawBridge"));
        assert_eq!(NODE_FLAGS[40], Some("StayInLane"));
        assert_eq!(NODE_FLAGS[43], Some("ManualBarrier"));

        // Newly recovered PNLF_ link flag bit 5 (enum c2804a82)
        assert_eq!(joaat_cs("PNLF_SingleTrack"), 0x593c_7f2f);
        assert_eq!(LINK_FLAGS[5], "SingleTrack");

        // Recovered RC_ road classes (enum 391d8bab)
        let expected_rc: [(u8, &str, u32); 10] = [
            (0, "Highway", 0x5f67_49f0),
            (1, "Expressway", 0x8bcc_3b8b),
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
    }

    #[test]
    fn corridor_ref_unpacking() {
        // (node_idx << 16) | ((link_slot << 1) | 1)
        assert_eq!(unpack_corridor_ref((1234 << 16) | ((5 << 1) | 1)), (1234, 5));
        assert_eq!(unpack_corridor_ref((63807 << 16) | 1), (63807, 0));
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
