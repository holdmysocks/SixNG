//! Pure-Rust Alembic Ogawa (`.abc`) writer targeting Unreal Engine 5 /
//! MetaHuman Groom Specification v1.5 (`AbcGeom_Curve_v2`).
//!
//! Zero external dependencies: writes standard Ogawa v0.1 / Alembic 1.8
//! archives directly from [`StrandPrim`] slices produced by [`crate::hairexport`]
//! or [`crate::groom`], so hair, beard, eyebrows, eyelashes, and animal fur
//! can be dragged straight into Unreal Engine 5 (`UGroomAsset` / MetaHuman
//! `UGroomBindingAsset`) or imported into Blender/Maya/Houdini.
//!
//! ## Coordinate & unit convention
//! - Input [`StrandPrim::positions`] are in RAGE Z-up metres (`[x, y, z]`)
//!   with optional glTF Y-up node matrix [`StrandPrim::transform`].
//! - Each point is converted to glTF/Maya Y-up (`[x, z, -y]`), transformed by
//!   `transform` when present, scaled by `100.0` to **centimetres**, mapped to
//!   the requested [`AbcSpace`] (`Ue` default: `[x, z, y]` = Unreal Engine 5 /
//!   MetaHuman left-handed Z-up cm with `+Z` up and `+Y` forward so UE 5.8
//!   imports upright with default `Rotation=(0,0,0), Scale=(1,1,1)`; `Maya`:
//!   `[x, y, z]` = right-handed Y-up cm for Maya/Houdini/Blender or UE's Maya
//!   preset `Rotation=(90,0,0), Scale=(1,-1,1)`), and finally translated by
//!   [`AbcOptions::offset_cm`].
//! - Strand diameters (`_WIDTH` in metres) are scaled to centimetres and written
//!   to both standard `AbcGeom::OCurves` `width` and `arbGeomParams/groom_width`.
//! - Root UVs (`TEXCOORD_0`, glTF top-down V) are converted to standard Alembic
//!   bottom-up V (`[u, 1.0 - v]`) in `arbGeomParams/groom_root_uv`.
//!
//! ## UE5 Groom v1.5 attributes emitted
//! - Root XForm (`/Groom`):
//!   - `.xform/.userProperties`: `groom_version_major = 1`, `groom_version_minor = 5`
//! - Per-piece `OXForm` -> `OCurves` (`AbcGeom_Curve_v2`, e.g. `/Groom/hair/hairShape`,
//!   `/Groom/hair_guides/hair_guidesShape`, `/Groom/beard/beardShape`, ...):
//!   - `.geom/P` (`V3fArray`, vertex scope, cm Y-up)
//!   - `.geom/nVertices` (`Int32Array`, CV count per strand)
//!   - `.geom/curveBasisAndType` (`[kLinear, kNonPeriodic, kNoBasis, 0]`)
//!   - `.geom/width` (`FloatArray`, vertex scope, diameter in cm)
//!   - `.geom/.selfBnds` (`Box3d`, 6×`f64` min/max bounds in cm)
//!   - `.geom/.arbGeomParams`:
//!     - `groom_width` (`FloatArray`, vertex scope, diameter in cm)
//!     - `groom_root_uv` (`V2fArray`, uniform scope, 1 per strand, Alembic bottom-up V)
//!     - `groom_group_id` (`Int32Array`, constant scope, shared by a piece & its `_guides`)
//!     - `groom_group_name` (`StringArray`, constant scope, e.g. `"hair"`, `"beard"`, `"brows"`, `"lashes"`)
//!     - `groom_guide` (`Int32Array`, constant scope `[1]` on guide objects only)
//!     - `groom_id` (`Int32Array`, uniform scope, 0-based unique strand index)
//!     - `groom_clumpid` (`Int32Array`, uniform scope, from `_CLUMP` when present)
//!     - `groom_color` (`C3fArray`, vertex scope, linear RGB from `COLOR_0` when present)

use crate::gltf::StrandPrim;
use std::collections::BTreeMap;

/// Metres to centimetres conversion (UE5 / Maya Alembic Groom units).
pub const METRES_TO_CM: f32 = 100.0;

/// Output coordinate space for `.abc` hair & fur grooms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AbcSpace {
    /// Unreal Engine 5 / MetaHuman native left-handed Z-up centimetres
    /// (`+Z` up, `+Y` forward, matching Maya Y-up after UE's
    /// `Scale=(1,-1,1) * RotX(+90 deg)`). Imports upright in UE 5.8 Groom
    /// Importer with default `Rotation=(0,0,0), Scale=(1,1,1)`.
    #[default]
    Ue,
    /// Maya / Blender / Houdini right-handed Y-up centimetres (`+Y` up,
    /// `+Z` forward). Imports upright in Blender/Maya/Houdini, or in UE 5.8
    /// with Conversion Settings `Rotation=(90,0,0), Scale=(1,-1,1)`.
    Maya,
}

impl AbcSpace {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ue" | "ue5" | "unreal" | "metahuman" | "zup" | "z-up" => Ok(Self::Ue),
            "maya" | "blender" | "yup" | "y-up" => Ok(Self::Maya),
            other => Err(format!("unknown --abc-space {other:?} (expected `ue` or `maya`)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ue => "ue",
            Self::Maya => "maya",
        }
    }

    /// Map a glTF/Maya right-handed Y-up point `(x, y, z)` to this output space.
    #[inline]
    pub fn from_yup(self, p: [f32; 3]) -> [f32; 3] {
        match self {
            // UE5 FTransform SRT: Scale(1, -1, 1) -> (x, -y, z), then LH RotX(+90 deg) -> (x, z, y).
            Self::Ue => [p[0], p[2], p[1]],
            Self::Maya => p,
        }
    }
}

/// Export options for [`strands_abc_with`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AbcOptions {
    pub space: AbcSpace,
    /// Translation offset in centimetres, applied in the output [`Self::space`].
    pub offset_cm: [f32; 3],
}

impl Default for AbcOptions {
    fn default() -> Self {
        Self { space: AbcSpace::Ue, offset_cm: [0.0; 3] }
    }
}

/// Parse a comma-separated `"X,Y,Z"` centimetre translation offset.
pub fn parse_offset_cm(spec: &str) -> Result<[f32; 3], String> {
    let parts: Vec<&str> = spec.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    if parts.len() != 3 {
        return Err(format!("invalid --abc-offset {spec:?}: expected `X,Y,Z` in cm"));
    }
    let mut out = [0.0f32; 3];
    for (i, s) in parts.iter().enumerate() {
        let v: f32 = s.parse().map_err(|_| format!("invalid number {s:?} in --abc-offset {spec:?}"))?;
        if !v.is_finite() {
            return Err(format!("non-finite value {s:?} in --abc-offset {spec:?}"));
        }
        out[i] = v;
    }
    Ok(out)
}

/// Read `SIXNG_ABC_OFFSET_CM` (comma-separated `"X,Y,Z"` in cm) when set.
pub fn env_offset_cm() -> Result<Option<[f32; 3]>, String> {
    match std::env::var("SIXNG_ABC_OFFSET_CM") {
        Ok(s) if !s.trim().is_empty() => parse_offset_cm(&s).map(Some),
        _ => Ok(None),
    }
}

/// Ogawa bit flag indicating a Data reference (rather than a Group reference).
const OGAWA_DATA_BIT: u64 = 1u64 << 63;

/// Alembic Plain-Old-Data (POD) type codes (`Alembic::Util::PlainOldDataType`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pod {
    Bool = 0,
    Uint8 = 1,
    Int8 = 2,
    Int32 = 6,
    Float32 = 10,
    Float64 = 11,
    String = 12,
}

/// Alembic property type codes (lowest 2 bits of property header `info`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PropKind {
    Compound = 0,
    Scalar = 1,
    Array = 2,
}

/// Deterministic 128-bit content hash used as Alembic sample/property key.
fn key128(data: &[u8]) -> [u8; 16] {
    let mut h1 = 0xcbf2_9ce4_8422_2325u64;
    let mut h2 = 0x8422_2325_cbf2_9ce4u64;
    for (i, &b) in data.iter().enumerate() {
        h1 = (h1 ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        h2 = (h2 ^ (b as u64).wrapping_add(i as u64)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&h1.to_le_bytes());
    out[8..].copy_from_slice(&h2.to_le_bytes());
    out
}

/// Low-level Ogawa v0.1 writer + Alembic indexed metadata table.
struct OgawaWriter {
    buf: Vec<u8>,
    /// Deduplicated metadata strings (index `1..=254`; `0` is empty `""`).
    meta: Vec<String>,
}

impl OgawaWriter {
    fn new() -> Self {
        let mut buf = Vec::with_capacity(64 * 1024);
        // 16-byte Ogawa header: magic "Ogawa", frozen 0xff, version [0, 1], root offset (patched on finish)
        buf.extend_from_slice(b"Ogawa\xff\x00\x01");
        buf.extend_from_slice(&0u64.to_le_bytes());
        Self { buf, meta: Vec::new() }
    }

    /// Intern a metadata string and return its 1-based table index (`0` = empty,
    /// `0xff` = inline fallback if more than 254 distinct entries exist).
    fn intern_meta(&mut self, s: &str) -> u8 {
        if s.is_empty() {
            return 0;
        }
        if let Some(pos) = self.meta.iter().position(|m| m == s) {
            return (pos + 1) as u8;
        }
        if self.meta.len() >= 254 || s.len() > 255 {
            return 0xff;
        }
        self.meta.push(s.to_string());
        self.meta.len() as u8
    }

    /// Write an Ogawa Data block (`[u64 size][bytes]`) and return its tagged reference.
    fn write_data(&mut self, data: &[u8]) -> u64 {
        if data.is_empty() {
            return OGAWA_DATA_BIT;
        }
        let pos = self.buf.len() as u64;
        self.buf.extend_from_slice(&(data.len() as u64).to_le_bytes());
        self.buf.extend_from_slice(data);
        pos | OGAWA_DATA_BIT
    }

    /// Write a keyed Alembic sample Data block (`[16B key][payload]`).
    fn write_keyed_data(&mut self, payload: &[u8]) -> u64 {
        let key = key128(payload);
        let pos = self.buf.len() as u64;
        let total = (16 + payload.len()) as u64;
        self.buf.extend_from_slice(&total.to_le_bytes());
        self.buf.extend_from_slice(&key);
        self.buf.extend_from_slice(payload);
        pos | OGAWA_DATA_BIT
    }

    /// Write an Ogawa Group block (`[u64 count][u64 child...]`) and return its offset.
    fn write_group(&mut self, children: &[u64]) -> u64 {
        if children.is_empty() {
            return 0;
        }
        let pos = self.buf.len() as u64;
        self.buf.extend_from_slice(&(children.len() as u64).to_le_bytes());
        for &c in children {
            self.buf.extend_from_slice(&c.to_le_bytes());
        }
        pos
    }

    /// Encode the indexed metadata table (`[u8 len][bytes]...`) as Data.
    fn write_indexed_meta(&mut self) -> u64 {
        let mut raw = Vec::new();
        for m in &self.meta {
            raw.push(m.len() as u8);
            raw.extend_from_slice(m.as_bytes());
        }
        self.write_data(&raw)
    }

    /// Patch the root group offset in the 16-byte Ogawa header and return the bytes.
    fn finish(mut self, root_group: u64) -> Vec<u8> {
        self.buf[8..16].copy_from_slice(&root_group.to_le_bytes());
        self.buf
    }
}

/// Property header entry serialized at the end of a CompoundProperty Ogawa group.
struct PropHeader {
    name: String,
    kind: PropKind,
    pod: Pod,
    extent: u8,
    meta: String,
    has_samples: bool,
    homogenous: bool,
}

impl PropHeader {
    fn compound(name: impl Into<String>, meta: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: PropKind::Compound,
            pod: Pod::Bool,
            extent: 0,
            meta: meta.into(),
            has_samples: false,
            homogenous: false,
        }
    }

    fn scalar(name: impl Into<String>, pod: Pod, extent: u8, meta: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: PropKind::Scalar,
            pod,
            extent,
            meta: meta.into(),
            has_samples: true,
            homogenous: true,
        }
    }

    fn array(name: impl Into<String>, pod: Pod, extent: u8, meta: impl Into<String>, homogenous: bool) -> Self {
        Self {
            name: name.into(),
            kind: PropKind::Array,
            pod,
            extent,
            meta: meta.into(),
            has_samples: true,
            homogenous,
        }
    }

    fn encode(&self, w: &mut OgawaWriter, out: &mut Vec<u8>) {
        let meta_idx = w.intern_meta(&self.meta);
        // Choose sizeHint: 0 = u8 (1B), 1 = u16 (2B), 2 = u32 (4B)
        let max_size = self.name.len().max(if meta_idx == 0xff { self.meta.len() } else { 0 }).max(1);
        let size_hint: u32 = if max_size <= u8::MAX as usize {
            0
        } else if max_size <= u16::MAX as usize {
            1
        } else {
            2
        };

        let mut info: u32 = (self.kind as u32) & 0x03;
        info |= (size_hint & 0x03) << 2;
        if self.kind != PropKind::Compound {
            info |= ((self.pod as u32) & 0x0f) << 4;
            if self.homogenous {
                info |= 1 << 10;
            }
            if self.has_samples {
                info |= 1 << 11;
            }
            info |= (self.extent as u32) << 12;
        }
        info |= (meta_idx as u32) << 20;
        out.extend_from_slice(&info.to_le_bytes());

        let write_sized = |dst: &mut Vec<u8>, v: u32| match size_hint {
            0 => dst.push(v as u8),
            1 => dst.extend_from_slice(&(v as u16).to_le_bytes()),
            _ => dst.extend_from_slice(&v.to_le_bytes()),
        };

        if self.kind != PropKind::Compound && self.has_samples {
            // nextSampleIndex = 1 (single static sample at t = 0)
            write_sized(out, 1);
        }
        write_sized(out, self.name.len() as u32);
        out.extend_from_slice(self.name.as_bytes());
        if meta_idx == 0xff {
            write_sized(out, self.meta.len() as u32);
            out.extend_from_slice(self.meta.as_bytes());
        }
    }
}

/// Write a CompoundProperty Ogawa group (`[child_prop_groups..., headers_data]`).
fn write_compound(w: &mut OgawaWriter, props: &[(PropHeader, u64)]) -> u64 {
    let mut header_bytes = Vec::new();
    let mut children = Vec::with_capacity(props.len() + 1);
    for (hdr, grp) in props {
        hdr.encode(w, &mut header_bytes);
        children.push(*grp);
    }
    children.push(w.write_data(&header_bytes));
    w.write_group(&children)
}

/// Write a 1-sample ScalarProperty Ogawa group (`[keyed_sample_data]`).
fn write_scalar(w: &mut OgawaWriter, payload: &[u8]) -> u64 {
    let d = w.write_keyed_data(payload);
    w.write_group(&[d])
}

/// Write a 1-sample fixed-size ArrayProperty Ogawa group (`[keyed_data, EMPTY_DIMS]`).
fn write_array(w: &mut OgawaWriter, payload: &[u8]) -> u64 {
    let d = w.write_keyed_data(payload);
    w.write_group(&[d, OGAWA_DATA_BIT])
}

/// Write a 1-sample String ArrayProperty (`[keyed_null_terminated_utf8, u64_count]`).
fn write_string_array(w: &mut OgawaWriter, strings: &[&str]) -> u64 {
    let mut payload = Vec::new();
    for s in strings {
        payload.extend_from_slice(s.as_bytes());
        payload.push(0);
    }
    let d = w.write_keyed_data(&payload);
    let dims = w.write_data(&(strings.len() as u64).to_le_bytes());
    w.write_group(&[d, dims])
}

/// Child object metadata entry serialized in a parent Object's trailing headers Data block.
struct ObjChild {
    name: String,
    meta: String,
    group: u64,
}

/// Write an Alembic Object Ogawa group (`[props_compound, child_obj_groups..., child_headers_and_hashes]`).
fn write_object(w: &mut OgawaWriter, props_compound: u64, children: &[ObjChild]) -> u64 {
    let mut header_bytes = Vec::new();
    let mut refs = Vec::with_capacity(children.len() + 2);
    refs.push(props_compound);
    for ch in children {
        header_bytes.extend_from_slice(&(ch.name.len() as u32).to_le_bytes());
        header_bytes.extend_from_slice(ch.name.as_bytes());
        let midx = w.intern_meta(&ch.meta);
        header_bytes.push(midx);
        if midx == 0xff {
            header_bytes.extend_from_slice(&(ch.meta.len() as u32).to_le_bytes());
            header_bytes.extend_from_slice(ch.meta.as_bytes());
        }
        refs.push(ch.group);
    }
    // 32-byte trailing property + children hash digest (deterministic)
    let h_prop = key128(&props_compound.to_le_bytes());
    let h_child = key128(&header_bytes);
    header_bytes.extend_from_slice(&h_prop);
    header_bytes.extend_from_slice(&h_child);
    refs.push(w.write_data(&header_bytes));
    w.write_group(&refs)
}

/// Write an identity `AbcGeom_Xform_v3` `.xform` compound property, optionally
/// including `.userProperties` (e.g. `groom_version_major`, `groom_version_minor`).
fn write_identity_xform(w: &mut OgawaWriter, user_props: Option<u64>) -> u64 {
    let inherits = write_scalar(w, &[1u8]);
    // 0x30 = kMatrixOperation (3 << 4)
    let ops = write_scalar(w, &[0x30u8]);
    let mut mat_bytes = [0u8; 16 * 8];
    let identity: [f64; 16] = [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ];
    for (i, &v) in identity.iter().enumerate() {
        mat_bytes[i * 8..(i + 1) * 8].copy_from_slice(&v.to_le_bytes());
    }
    let vals = write_scalar(w, &mat_bytes);

    let mut xform_props = vec![
        (PropHeader::scalar(".inherits", Pod::Bool, 1, ""), inherits),
        (PropHeader::scalar(".ops", Pod::Uint8, 1, ""), ops),
        (PropHeader::scalar(".vals", Pod::Float64, 16, ""), vals),
    ];
    if let Some(up) = user_props {
        xform_props.push((PropHeader::compound(".userProperties", ""), up));
    }
    let xform = write_compound(w, &xform_props);
    let visible = write_scalar(w, &[1u8]);
    write_compound(
        w,
        &[
            (PropHeader::compound(".xform", "schema=AbcGeom_Xform_v3"), xform),
            (PropHeader::scalar("visible", Pod::Int8, 1, ""), visible),
        ],
    )
}

/// Sanitize an Alembic object name (ASCII alphanumeric + `_`, non-empty, no `/` or spaces).
fn sanitize_abc_name(raw: &str, fallback: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    let s = s.trim_matches('_').to_string();
    if s.is_empty() {
        fallback.to_string()
    } else if s.as_bytes()[0].is_ascii_digit() {
        format!("g_{s}")
    } else {
        s
    }
}

/// Determine whether a [`StrandPrim`] represents simulation guide strands rather
/// than render strands.
fn is_guide_prim(p: &StrandPrim) -> bool {
    p.extras["guides"].as_bool() == Some(true)
        || p.extras["kind"].as_str() == Some("guides")
        || p.name.ends_with("_guides")
}

/// Canonical UE5 groom group name for a [`StrandPrim`]: strips `_guides` and
/// prefers `extras["slot"]` when non-empty (so `hair` & `hair_guides`, `beard`
/// & `beard_guides`, `brows` & `brows_guides`, `lashes` & `lashes_guides` share
/// the exact same `groom_group_id` and `groom_group_name`).
fn group_key(p: &StrandPrim) -> String {
    if let Some(slot) = p.extras["slot"].as_str().filter(|s| !s.is_empty()) {
        return sanitize_abc_name(&slot.to_ascii_lowercase(), "hair");
    }
    let base = p.name.strip_suffix("_guides").unwrap_or(&p.name);
    sanitize_abc_name(&base.to_ascii_lowercase(), "hair")
}

/// Assign deterministic UE5 `groom_group_id` values: standard slots get stable
/// low IDs (`hair = 0`, `brows = 1`, `lashes = 2`, `beard = 3`), and any extra
/// slots (body hair, fur pieces) get sequential IDs in first-seen order.
fn assign_group_ids(prims: &[&StrandPrim]) -> BTreeMap<String, i32> {
    let mut map: BTreeMap<String, i32> = BTreeMap::new();
    let mut used = std::collections::BTreeSet::new();
    let preferred = [("hair", 0), ("brows", 1), ("lashes", 2), ("beard", 3)];
    let mut keys: Vec<String> = Vec::new();
    for p in prims {
        let k = group_key(p);
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    for (name, id) in preferred {
        if keys.iter().any(|k| k == name) {
            map.insert(name.to_string(), id);
            used.insert(id);
        }
    }
    let mut next_id = 0i32;
    for k in keys {
        if map.contains_key(&k) {
            continue;
        }
        while used.contains(&next_id) {
            next_id += 1;
        }
        map.insert(k, next_id);
        used.insert(next_id);
    }
    map
}

/// Convert a single [`StrandPrim`] into an `OCurves` (`AbcGeom_Curve_v2`)
/// Ogawa object group, returning `(curves_group, [min_x, min_y, min_z, max_x, max_y, max_z])`.
fn write_curves_piece(
    w: &mut OgawaWriter,
    p: &StrandPrim,
    group_id: i32,
    group_name: &str,
    is_guide: bool,
    opts: AbcOptions,
) -> (u64, [f64; 6]) {
    let k = p.k;
    let n_pts = p.positions.len();
    let n_strands = n_pts / k;

    // Optional node transform (glTF Y-up column-major 4x4) + uniform scale factor for widths.
    let mat = p.transform.map(|m| glam::Mat4::from_cols_array(&m));
    let width_scale = mat
        .map(|m| {
            let sx = m.x_axis.truncate().length();
            let sy = m.y_axis.truncate().length();
            let sz = m.z_axis.truncate().length();
            let avg = (sx + sy + sz) / 3.0;
            if avg.is_finite() && avg > 1e-4 { avg } else { 1.0 }
        })
        .unwrap_or(1.0);

    // 1. P (V3fArray, cm in opts.space + opts.offset_cm) + exact bounding box
    let mut p_bytes = Vec::with_capacity(n_pts * 12);
    let mut bmin = [f64::INFINITY; 3];
    let mut bmax = [f64::NEG_INFINITY; 3];
    for &v in &p.positions {
        // RAGE Z-up metres -> glTF/Maya Y-up metres -> optional bone transform -> cm -> output space + offset
        let y_m = glam::Vec3::new(v[0], v[2], -v[1]);
        let transformed = mat.map_or(y_m, |m| m.transform_point3(y_m));
        let cm = opts.space.from_yup((transformed * METRES_TO_CM).to_array());
        let arr = [
            cm[0] + opts.offset_cm[0],
            cm[1] + opts.offset_cm[1],
            cm[2] + opts.offset_cm[2],
        ];
        for axis in 0..3 {
            let d = arr[axis] as f64;
            if d < bmin[axis] {
                bmin[axis] = d;
            }
            if d > bmax[axis] {
                bmax[axis] = d;
            }
            p_bytes.extend_from_slice(&arr[axis].to_le_bytes());
        }
    }
    if !bmin[0].is_finite() {
        bmin = [0.0; 3];
        bmax = [0.0; 3];
    }
    let bounds = [bmin[0], bmin[1], bmin[2], bmax[0], bmax[1], bmax[2]];
    let mut sb_bytes = [0u8; 48];
    for (i, &b) in bounds.iter().enumerate() {
        sb_bytes[i * 8..(i + 1) * 8].copy_from_slice(&b.to_le_bytes());
    }

    // 2. nVertices (Int32Array, k per strand)
    let mut nv_bytes = Vec::with_capacity(n_strands * 4);
    let ki = k as i32;
    for _ in 0..n_strands {
        nv_bytes.extend_from_slice(&ki.to_le_bytes());
    }

    // 3. width & groom_width (FloatArray, vertex scope, diameter in cm)
    let width_src = p.attrs.iter().find(|a| a.0 == "_WIDTH" && a.1.len() == n_pts).map(|a| a.1.as_slice());
    let mut w_bytes = Vec::with_capacity(n_pts * 4);
    for i in 0..n_pts {
        // Default 0.0001 m = 0.01 cm (0.1 mm) if `_WIDTH` was absent or degenerate.
        let w_m = width_src.map_or(0.0001, |s| s[i]).max(1e-5);
        let w_cm = w_m * width_scale * METRES_TO_CM;
        w_bytes.extend_from_slice(&w_cm.to_le_bytes());
    }

    // 4. arbGeomParams (UE5 Groom Specification v1.5)
    let mut arb_props: Vec<(PropHeader, u64)> = Vec::new();

    // 4a. groom_width (vtx, float32, cm)
    let gw_grp = write_array(w, &w_bytes);
    arb_props.push((
        PropHeader::array(
            "groom_width",
            Pod::Float32,
            1,
            "arrayExtent=1;geoScope=vtx;isGeomParam=true;podExtent=1;podName=float32_t",
            true,
        ),
        gw_grp,
    ));

    // 4b. groom_root_uv (uni, V2f, 1 per strand, Alembic bottom-up V = 1 - gltf_v)
    if p.uv.len() == n_pts {
        let mut ruv_bytes = Vec::with_capacity(n_strands * 8);
        for s in 0..n_strands {
            let uv = p.uv[s * k];
            ruv_bytes.extend_from_slice(&uv[0].to_le_bytes());
            ruv_bytes.extend_from_slice(&(1.0 - uv[1]).to_le_bytes());
        }
        let ruv_grp = write_array(w, &ruv_bytes);
        arb_props.push((
            PropHeader::array(
                "groom_root_uv",
                Pod::Float32,
                2,
                "arrayExtent=1;geoScope=uni;interpretation=vector;isGeomParam=true;podExtent=2;podName=float32_t",
                false,
            ),
            ruv_grp,
        ));
    }

    // 4c. groom_group_id (con, int32[1])
    let gid_grp = write_array(w, &group_id.to_le_bytes());
    arb_props.push((
        PropHeader::array(
            "groom_group_id",
            Pod::Int32,
            1,
            "arrayExtent=1;geoScope=con;isGeomParam=true;podExtent=1;podName=int32_t",
            true,
        ),
        gid_grp,
    ));

    // 4d. groom_group_name (con, string[1])
    let gname_grp = write_string_array(w, &[group_name]);
    arb_props.push((
        PropHeader::array(
            "groom_group_name",
            Pod::String,
            1,
            "arrayExtent=1;geoScope=con;isGeomParam=true;podExtent=1;podName=string",
            false,
        ),
        gname_grp,
    ));

    // 4e. groom_guide (con, int32[1] = 1 on guide strand objects only)
    if is_guide {
        let gguide_grp = write_array(w, &1i32.to_le_bytes());
        arb_props.push((
            PropHeader::array(
                "groom_guide",
                Pod::Int32,
                1,
                "arrayExtent=1;geoScope=con;isGeomParam=true;podExtent=1;podName=int32_t",
                true,
            ),
            gguide_grp,
        ));
    }

    // 4f. groom_id (uni, int32 per strand)
    let mut id_bytes = Vec::with_capacity(n_strands * 4);
    for s in 0..n_strands {
        id_bytes.extend_from_slice(&(s as i32).to_le_bytes());
    }
    let id_grp = write_array(w, &id_bytes);
    arb_props.push((
        PropHeader::array(
            "groom_id",
            Pod::Int32,
            1,
            "arrayExtent=1;geoScope=uni;isGeomParam=true;podExtent=1;podName=int32_t",
            true,
        ),
        id_grp,
    ));

    // 4g. groom_clumpid (uni, int32 per strand, when `_CLUMP` is populated)
    if let Some((_, cl)) = p.attrs.iter().find(|a| a.0 == "_CLUMP" && a.1.len() == n_pts) {
        if cl.iter().any(|&v| v > 0.0) {
            let mut cl_bytes = Vec::with_capacity(n_strands * 4);
            for s in 0..n_strands {
                cl_bytes.extend_from_slice(&(cl[s * k].round() as i32).to_le_bytes());
            }
            let cl_grp = write_array(w, &cl_bytes);
            arb_props.push((
                PropHeader::array(
                    "groom_clumpid",
                    Pod::Int32,
                    1,
                    "arrayExtent=1;geoScope=uni;isGeomParam=true;podExtent=1;podName=int32_t",
                    true,
                ),
                cl_grp,
            ));
        }
    }

    // 4h. groom_color (vtx, C3f linear RGB, when `COLOR_0` is populated)
    if p.colour.len() == n_pts {
        let mut col_bytes = Vec::with_capacity(n_pts * 12);
        for &c in &p.colour {
            col_bytes.extend_from_slice(&c[0].clamp(0.0, 1.0).to_le_bytes());
            col_bytes.extend_from_slice(&c[1].clamp(0.0, 1.0).to_le_bytes());
            col_bytes.extend_from_slice(&c[2].clamp(0.0, 1.0).to_le_bytes());
        }
        let col_grp = write_array(w, &col_bytes);
        arb_props.push((
            PropHeader::array(
                "groom_color",
                Pod::Float32,
                3,
                "arrayExtent=1;geoScope=vtx;interpretation=rgb;isGeomParam=true;podExtent=3;podName=float32_t",
                false,
            ),
            col_grp,
        ));
    }

    // 4i. Optional constant-scope hairstyle & hair-colour preset metadata
    // (preserves UE5 `groom_group_name` and `groom_color` untouched).
    for (json_key, abc_key) in [
        ("hairstyle_name", "groom_hairstyle_name"),
        ("placeholder", "groom_placeholder"),
        ("colour_name", "groom_colour_name"),
        ("hair_preset", "groom_hair_preset"),
        ("colour_set", "groom_colour_set"),
    ] {
        if let Some(val) = p.extras[json_key].as_str().filter(|s| !s.is_empty()) {
            let grp = write_string_array(w, &[val]);
            arb_props.push((
                PropHeader::array(
                    abc_key,
                    Pod::String,
                    1,
                    "arrayExtent=1;geoScope=con;isGeomParam=true;podExtent=1;podName=string",
                    false,
                ),
                grp,
            ));
        }
    }
    if let Some(idx) = p.extras["colour_palette_index"].as_i64() {
        let idx_i32 = idx.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let grp = write_array(w, &idx_i32.to_le_bytes());
        arb_props.push((
            PropHeader::array(
                "groom_colour_palette_index",
                Pod::Int32,
                1,
                "arrayExtent=1;geoScope=con;isGeomParam=true;podExtent=1;podName=int32_t",
                true,
            ),
            grp,
        ));
    }
    for (json_key, abc_key) in [
        ("colour_root_linear", "groom_colour_root_linear"),
        ("colour_tip_linear", "groom_colour_tip_linear"),
    ] {
        if let Some(arr) = p.extras[json_key].as_array().filter(|a| a.len() == 3) {
            let mut rgb = [0u8; 12];
            for i in 0..3 {
                let v = (arr[i].as_f64().unwrap_or(0.0) as f32).clamp(0.0, 1.0);
                rgb[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
            }
            let grp = write_array(w, &rgb);
            arb_props.push((
                PropHeader::array(
                    abc_key,
                    Pod::Float32,
                    3,
                    "arrayExtent=1;geoScope=con;interpretation=rgb;isGeomParam=true;podExtent=3;podName=float32_t",
                    false,
                ),
                grp,
            ));
        }
    }

    let arb_grp = write_compound(w, &arb_props);

    // 5. `.geom` compound (`AbcGeom_Curve_v2`)
    let sb_grp = write_scalar(w, &sb_bytes);
    let p_grp = write_array(w, &p_bytes);
    let nv_grp = write_array(w, &nv_bytes);
    // [type = kLinear (1), wrap = kNonPeriodic (0), basis = kNoBasis (0), 0]
    let cbt_grp = write_scalar(w, &[1u8, 0u8, 0u8, 0u8]);
    let w_grp = write_array(w, &w_bytes);
    let geom_grp = write_compound(
        w,
        &[
            (PropHeader::scalar(".selfBnds", Pod::Float64, 6, "interpretation=box"), sb_grp),
            (PropHeader::array("P", Pod::Float32, 3, "geoScope=vtx;interpretation=point", false), p_grp),
            (PropHeader::array("nVertices", Pod::Int32, 1, "", true), nv_grp),
            (PropHeader::scalar("curveBasisAndType", Pod::Uint8, 4, ""), cbt_grp),
            (
                PropHeader::array(
                    "width",
                    Pod::Float32,
                    1,
                    "arrayExtent=1;geoScope=vtx;isGeomParam=true;podExtent=1;podName=float32_t",
                    true,
                ),
                w_grp,
            ),
            (PropHeader::compound(".arbGeomParams", ""), arb_grp),
        ],
    );
    let obj_props = write_compound(
        w,
        &[(
            PropHeader::compound(
                ".geom",
                "schema=AbcGeom_Curve_v2;schemaBaseType=AbcGeom_GeomBase_v1",
            ),
            geom_grp,
        )],
    );
    let curves_obj = write_object(w, obj_props, &[]);
    (curves_obj, bounds)
}

/// Build an Unreal Engine 5 / MetaHuman Groom v1.5 Alembic Ogawa (`.abc`)
/// archive from [`StrandPrim`] slices using default options
/// ([`AbcSpace::Ue`] Z-up cm, zero offset).
pub fn strands_abc(name: &str, prims: &[StrandPrim]) -> Vec<u8> {
    strands_abc_with(name, prims, AbcOptions::default())
}

/// Like [`strands_abc`], with configurable output coordinate space
/// ([`AbcSpace::Ue`] vs [`AbcSpace::Maya`]) and centimetre translation offset.
///
/// Pieces are grouped under a root `/<name>` `OXForm` carrying
/// `groom_version_major = 1` and `groom_version_minor = 5`, with one
/// `OXForm` -> `OCurves` (`AbcGeom_Curve_v2`) child per piece (and per
/// `_guides` piece, linked to its render strands via shared `groom_group_id`
/// and `groom_group_name`).
pub fn strands_abc_with(name: &str, prims: &[StrandPrim], opts: AbcOptions) -> Vec<u8> {
    let valid: Vec<&StrandPrim> = prims
        .iter()
        .filter(|p| p.k >= 2 && !p.positions.is_empty() && p.positions.len() % p.k == 0)
        .collect();

    let group_ids = assign_group_ids(&valid);
    let mut w = OgawaWriter::new();

    // Archive version (0) and Alembic library version (10803 = 1.8.3)
    let arch_ver = w.write_data(&0i32.to_le_bytes());
    let file_ver = w.write_data(&10803i32.to_le_bytes());

    // Build each piece as OXForm -> OCurves underneath `/<root_name>`
    let mut piece_children: Vec<ObjChild> = Vec::with_capacity(valid.len());
    let mut used_names: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_min = [f64::INFINITY; 3];
    let mut total_max = [f64::NEG_INFINITY; 3];

    for p in &valid {
        let gname = group_key(p);
        let gid = *group_ids.get(&gname).unwrap_or(&0);
        let is_guide = is_guide_prim(p);

        let base_name = sanitize_abc_name(&p.name, if is_guide { "guides" } else { "strands" });
        let count = used_names.entry(base_name.clone()).or_insert(0);
        let xform_name = if *count == 0 {
            base_name.clone()
        } else {
            format!("{base_name}_{}", *count)
        };
        *count += 1;
        let shape_name = format!("{xform_name}Shape");

        let (curves_obj, bnds) = write_curves_piece(&mut w, p, gid, &gname, is_guide, opts);
        for axis in 0..3 {
            if bnds[axis] < total_min[axis] {
                total_min[axis] = bnds[axis];
            }
            if bnds[axis + 3] > total_max[axis] {
                total_max[axis] = bnds[axis + 3];
            }
        }

        let xform_props = write_identity_xform(&mut w, None);
        let xform_obj = write_object(
            &mut w,
            xform_props,
            &[ObjChild {
                name: shape_name,
                meta: "schema=AbcGeom_Curve_v2;schemaBaseType=AbcGeom_GeomBase_v1;schemaObjTitle=AbcGeom_Curve_v2:.geom".to_string(),
                group: curves_obj,
            }],
        );
        piece_children.push(ObjChild {
            name: xform_name,
            meta: "schema=AbcGeom_Xform_v3;schemaObjTitle=AbcGeom_Xform_v3:.xform".to_string(),
            group: xform_obj,
        });
    }

    if !total_min[0].is_finite() {
        total_min = [0.0; 3];
        total_max = [0.0; 3];
    }

    // Root groom XForm carrying UE5 Groom Spec v1.5 version properties + optional primary style/colour summary
    let major_grp = write_scalar(&mut w, &1i32.to_le_bytes());
    let minor_grp = write_scalar(&mut w, &5i32.to_le_bytes());
    let mut user_prop_list = vec![
        (PropHeader::scalar("groom_version_major", Pod::Int32, 1, ""), major_grp),
        (PropHeader::scalar("groom_version_minor", Pod::Int32, 1, ""), minor_grp),
    ];
    let primary_piece = valid
        .iter()
        .copied()
        .find(|p| !is_guide_prim(p) && p.extras["slot"].as_str() == Some("hair"))
        .or_else(|| valid.iter().copied().find(|p| !is_guide_prim(p)));
    if let Some(pp) = primary_piece {
        for (json_key, prop_key) in [
            ("hairstyle_name", "sixng_hairstyle_name"),
            ("colour_name", "sixng_colour_name"),
            ("hair_preset", "sixng_hair_preset"),
            ("colour_set", "sixng_colour_set"),
        ] {
            if let Some(val) = pp.extras[json_key].as_str().filter(|s| !s.is_empty()) {
                let grp = write_string_array(&mut w, &[val]);
                user_prop_list.push((PropHeader::array(prop_key, Pod::String, 1, "", false), grp));
            }
        }
    }
    let groom_user_props = write_compound(&mut w, &user_prop_list);
    let root_xform_props = write_identity_xform(&mut w, Some(groom_user_props));
    let root_xform_name = sanitize_abc_name(name, "Groom");
    let root_xform_obj = write_object(&mut w, root_xform_props, &piece_children);

    // Archive root `/` object with `.childBnds`
    let mut cb_bytes = [0u8; 48];
    for axis in 0..3 {
        cb_bytes[axis * 8..(axis + 1) * 8].copy_from_slice(&total_min[axis].to_le_bytes());
        cb_bytes[(axis + 3) * 8..(axis + 4) * 8].copy_from_slice(&total_max[axis].to_le_bytes());
    }
    let cb_grp = write_scalar(&mut w, &cb_bytes);
    let root_props = write_compound(
        &mut w,
        &[(PropHeader::scalar(".childBnds", Pod::Float64, 6, "interpretation=box"), cb_grp)],
    );
    let root_obj = write_object(
        &mut w,
        root_props,
        &[ObjChild {
            name: root_xform_name,
            meta: "schema=AbcGeom_Xform_v3;schemaObjTitle=AbcGeom_Xform_v3:.xform".to_string(),
            group: root_xform_obj,
        }],
    );

    // Archive metadata string
    let desc = match opts.space {
        AbcSpace::Ue => "_ai_AlembicVersion=Alembic 1.8.3;_ai_Application=SixNG Extractor;_ai_Description=UE5 MetaHuman Groom v1.5 (cm Z-up UE native)",
        AbcSpace::Maya => "_ai_AlembicVersion=Alembic 1.8.3;_ai_Application=SixNG Extractor;_ai_Description=UE5 MetaHuman Groom v1.5 (cm Y-up Maya)",
    };
    let arch_meta = w.write_data(desc.as_bytes());

    // Default identity TimeSampling (max_sample = 1, time_per_cycle = 1.0, num_samples = 1, t[0] = 0.0)
    let mut ts_bytes = Vec::with_capacity(24);
    ts_bytes.extend_from_slice(&1u32.to_le_bytes());
    ts_bytes.extend_from_slice(&1.0f64.to_le_bytes());
    ts_bytes.extend_from_slice(&1u32.to_le_bytes());
    ts_bytes.extend_from_slice(&0.0f64.to_le_bytes());
    let time_samplings = w.write_data(&ts_bytes);

    // Indexed metadata table (written AFTER all objects/properties have interned their strings)
    let indexed_meta = w.write_indexed_meta();

    let root_group = w.write_group(&[arch_ver, file_ver, root_obj, arch_meta, time_samplings, indexed_meta]);
    w.finish(root_group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read_u64(buf: &[u8], off: usize) -> u64 {
        u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
    }

    fn read_group(buf: &[u8], off: u64) -> Vec<u64> {
        assert_eq!(off & OGAWA_DATA_BIT, 0, "expected Ogawa group ref");
        let pos = off as usize;
        let cnt = read_u64(buf, pos) as usize;
        (0..cnt).map(|i| read_u64(buf, pos + 8 + i * 8)).collect()
    }

    fn read_data(buf: &[u8], ref_u64: u64) -> &[u8] {
        assert_ne!(ref_u64 & OGAWA_DATA_BIT, 0, "expected Ogawa data ref");
        let pos = (ref_u64 & !OGAWA_DATA_BIT) as usize;
        if pos == 0 {
            return &[];
        }
        let sz = read_u64(buf, pos) as usize;
        &buf[pos + 8..pos + 8 + sz]
    }

    #[test]
    fn strands_abc_writes_valid_ogawa_ue5_groom_v1_5() {
        let hair = StrandPrim {
            name: "hair".into(),
            k: 3,
            // RAGE Z-up metres: (0.1, -0.2, 1.7) -> Y-up cm: (10, 170, 20)
            positions: vec![
                [0.1, -0.2, 1.7],
                [0.1, -0.2, 1.6],
                [0.1, -0.2, 1.5],
                [0.2, -0.2, 1.7],
                [0.2, -0.2, 1.6],
                [0.2, -0.2, 1.5],
            ],
            uv: vec![[0.25, 0.2], [0.25, 0.2], [0.25, 0.2], [0.75, 0.4], [0.75, 0.4], [0.75, 0.4]],
            colour: vec![[0.3, 0.2, 0.1, 1.0]; 6],
            attrs: vec![
                ("_WIDTH".into(), vec![0.00012; 6]),
                ("_CLUMP".into(), vec![1.0, 1.0, 1.0, 2.0, 2.0, 2.0]),
                ("_VARIANT".into(), vec![0.0; 6]),
            ],
            transform: None,
            extras: json!({"slot": "hair"}),
        };
        let hair_guides = StrandPrim {
            name: "hair_guides".into(),
            k: 3,
            positions: vec![[0.1, -0.2, 1.7], [0.1, -0.2, 1.6], [0.1, -0.2, 1.5]],
            uv: vec![[0.25, 0.2]; 3],
            colour: Vec::new(),
            attrs: vec![("_WIDTH".into(), vec![0.00012; 3])],
            transform: None,
            extras: json!({"slot": "hair", "kind": "guides"}),
        };
        let beard = StrandPrim {
            name: "beard".into(),
            k: 2,
            positions: vec![[0.0, -0.1, 1.55], [0.0, -0.1, 1.50]],
            uv: vec![[0.5, 0.6]; 2],
            colour: vec![[0.15, 0.10, 0.08, 1.0]; 2],
            attrs: vec![("_WIDTH".into(), vec![0.00015; 2])],
            transform: None,
            extras: json!({"slot": "beard"}),
        };

        let bytes = strands_abc("cs_test_hair", &[hair, hair_guides, beard]);

        // 1. Validate 16-byte Ogawa header
        assert_eq!(&bytes[..5], b"Ogawa");
        assert_eq!(bytes[5], 0xff);
        assert_eq!(&bytes[6..8], &[0, 1]);
        let root_off = read_u64(&bytes, 8);
        let root = read_group(&bytes, root_off);
        assert_eq!(root.len(), 6);
        assert_eq!(i32::from_le_bytes(read_data(&bytes, root[0]).try_into().unwrap()), 0);
        assert_eq!(i32::from_le_bytes(read_data(&bytes, root[1]).try_into().unwrap()), 10803);

        let arch_meta = std::str::from_utf8(read_data(&bytes, root[3])).unwrap();
        assert!(arch_meta.contains("SixNG Extractor"));

        // 2. Validate root object -> /cs_test_hair -> 3 piece XForms (hair, hair_guides, beard)
        let top_obj = read_group(&bytes, root[2]);
        assert_eq!(top_obj.len(), 3); // [props, cs_test_hair, headers]
        let groom_xform = read_group(&bytes, top_obj[1]);
        assert_eq!(groom_xform.len(), 5); // [props, hair, hair_guides, beard, headers]

        // 3. Validate hair curves P (cm Y-up), nVertices, width, and UE5 arbGeomParams
        let hair_xform = read_group(&bytes, groom_xform[1]);
        let hair_shape = read_group(&bytes, hair_xform[1]);
        let shape_props = read_group(&bytes, hair_shape[0]);
        let geom = read_group(&bytes, shape_props[0]);
        let geom_hdrs = String::from_utf8_lossy(read_data(&bytes, *geom.last().unwrap()));
        assert!(geom_hdrs.contains(".arbGeomParams"));

        // P is child 1 of .geom ([.selfBnds, P, nVertices, curveBasisAndType, width, .arbGeomParams, headers])
        // Default AbcSpace::Ue: RAGE Z-up (0.1, -0.2, 1.7) m -> UE Z-up LH (10, +20 forward, +170 up) cm
        let p_prop = read_group(&bytes, geom[1]);
        let p_raw = &read_data(&bytes, p_prop[0])[16..];
        let p0 = [
            f32::from_le_bytes(p_raw[0..4].try_into().unwrap()),
            f32::from_le_bytes(p_raw[4..8].try_into().unwrap()),
            f32::from_le_bytes(p_raw[8..12].try_into().unwrap()),
        ];
        assert!((p0[0] - 10.0).abs() < 1e-4);
        assert!((p0[1] - 20.0).abs() < 1e-4);
        assert!((p0[2] - 170.0).abs() < 1e-4);

        // arbGeomParams is child 5 of .geom
        let arb = read_group(&bytes, geom[5]);
        let arb_hdr_bytes = read_data(&bytes, *arb.last().unwrap());
        let arb_hdr_lossy = String::from_utf8_lossy(arb_hdr_bytes);
        for required in ["groom_width", "groom_root_uv", "groom_group_id", "groom_group_name", "groom_id", "groom_clumpid", "groom_color"] {
            assert!(arb_hdr_lossy.contains(required), "missing {required} in arbGeomParams");
        }
        assert!(!arb_hdr_lossy.contains("groom_guide"), "render strands must not carry groom_guide=1");

        // Verify flipped Alembic bottom-up V on groom_root_uv (0.2 -> 0.8, 0.4 -> 0.6)
        let ruv_prop = read_group(&bytes, arb[1]);
        let ruv_raw = &read_data(&bytes, ruv_prop[0])[16..];
        let v0 = f32::from_le_bytes(ruv_raw[4..8].try_into().unwrap());
        let v1 = f32::from_le_bytes(ruv_raw[12..16].try_into().unwrap());
        assert!((v0 - 0.8).abs() < 1e-5);
        assert!((v1 - 0.6).abs() < 1e-5);

        // Verify hair_guides shares group_id=0 with hair AND carries groom_guide=1
        let guide_xform = read_group(&bytes, groom_xform[2]);
        let guide_shape = read_group(&bytes, guide_xform[1]);
        let guide_geom = read_group(&bytes, read_group(&bytes, guide_shape[0])[0]);
        let guide_arb = read_group(&bytes, guide_geom[5]);
        let guide_arb_hdrs = String::from_utf8_lossy(read_data(&bytes, *guide_arb.last().unwrap()));
        assert!(guide_arb_hdrs.contains("groom_guide"));
        let guide_gid_raw = &read_data(&bytes, read_group(&bytes, guide_arb[2])[0])[16..];
        assert_eq!(i32::from_le_bytes(guide_gid_raw[..4].try_into().unwrap()), 0);

        // Verify beard gets stable group_id=3
        let beard_xform = read_group(&bytes, groom_xform[3]);
        let beard_shape = read_group(&bytes, beard_xform[1]);
        let beard_geom = read_group(&bytes, read_group(&bytes, beard_shape[0])[0]);
        let beard_arb = read_group(&bytes, beard_geom[5]);
        let beard_gid_raw = &read_data(&bytes, read_group(&bytes, beard_arb[2])[0])[16..];
        assert_eq!(i32::from_le_bytes(beard_gid_raw[..4].try_into().unwrap()), 3);
    }

    #[test]
    fn strands_abc_applies_node_transform_and_scales_width() {
        // 2x uniform scale + +0.10 m Y translation in glTF Y-up space
        let mat = glam::Mat4::from_scale_rotation_translation(
            glam::Vec3::splat(2.0),
            glam::Quat::IDENTITY,
            glam::Vec3::new(0.0, 0.10, 0.0),
        );
        let p = StrandPrim {
            name: "hair".into(),
            k: 2,
            positions: vec![[0.0, 0.0, 1.0], [0.0, 0.0, 1.1]],
            uv: vec![[0.5, 0.5]; 2],
            colour: Vec::new(),
            attrs: vec![("_WIDTH".into(), vec![0.0001; 2])],
            transform: Some(mat.to_cols_array()),
            extras: json!({"slot": "hair"}),
        };
        let bytes = strands_abc("scaled", &[p]);
        let root = read_group(&bytes, read_u64(&bytes, 8));
        let top_obj = read_group(&bytes, root[2]);
        let groom_xform = read_group(&bytes, top_obj[1]);
        let hair_xform = read_group(&bytes, groom_xform[1]);
        let hair_shape = read_group(&bytes, hair_xform[1]);
        let geom = read_group(&bytes, read_group(&bytes, hair_shape[0])[0]);

        // In default Ue space: (0, 1.0, 0) * 2 + (0, 0.10, 0) = (0, 2.10, 0) m Y-up -> (0, 0, 210) cm Z-up
        let p_raw = &read_data(&bytes, read_group(&bytes, geom[1])[0])[16..];
        let pz = f32::from_le_bytes(p_raw[8..12].try_into().unwrap());
        assert!((pz - 210.0).abs() < 1e-4, "expected 210 cm Z-up, got {pz}");

        // width: 0.0001 m * 2.0 * 100 = 0.02 cm
        let w_raw = &read_data(&bytes, read_group(&bytes, geom[4])[0])[16..];
        let w0 = f32::from_le_bytes(w_raw[0..4].try_into().unwrap());
        assert!((w0 - 0.02).abs() < 1e-6, "expected 0.02 cm, got {w0}");
    }

    #[test]
    fn ue_space_matches_ue5_maya_conversion_matrix_and_applies_offset_cm() {
        // Explicit verification of UE5 FGroomConversionSettings SRT order:
        // Scale(1, -1, 1) * LH FRotationMatrix(Roll = +90 deg around X)
        // Row-vector UE matrix for Roll=+90:
        //   Row 0 (X): (1, 0, 0)
        //   Row 1 (Y): (0, 0, -1)
        //   Row 2 (Z): (0, 1, 0)
        let ue_convert_maya = |m: [f32; 3]| -> [f32; 3] {
            let s = [m[0], -m[1], m[2]]; // Scale(1, -1, 1)
            [s[0], s[2], -s[1]] // s * RotX(+90 deg LH)
        };

        // Sample asymmetric head points in RAGE Z-up metres (+X right, -Y nose/forward, +Z crown/up)
        let pts_rage = [[0.08, -0.10, 0.68], [0.0, 0.0, 0.85]];
        let prim = StrandPrim {
            name: "hair".into(),
            k: 2,
            positions: pts_rage.to_vec(),
            uv: vec![[0.5, 0.5]; 2],
            colour: Vec::new(),
            attrs: vec![("_WIDTH".into(), vec![0.0001; 2])],
            transform: None,
            extras: json!({"slot": "hair"}),
        };

        let read_p0 = |bytes: &[u8]| -> [f32; 3] {
            let root = read_group(bytes, read_u64(bytes, 8));
            let groom = read_group(bytes, read_group(bytes, root[2])[1]);
            let shape = read_group(bytes, read_group(bytes, groom[1])[1]);
            let geom = read_group(bytes, read_group(bytes, shape[0])[0]);
            let raw = &read_data(bytes, read_group(bytes, geom[1])[0])[16..];
            [
                f32::from_le_bytes(raw[0..4].try_into().unwrap()),
                f32::from_le_bytes(raw[4..8].try_into().unwrap()),
                f32::from_le_bytes(raw[8..12].try_into().unwrap()),
            ]
        };

        let maya_bytes = strands_abc_with("m", std::slice::from_ref(&prim), AbcOptions { space: AbcSpace::Maya, offset_cm: [0.0; 3] });
        let ue_bytes = strands_abc_with("u", std::slice::from_ref(&prim), AbcOptions { space: AbcSpace::Ue, offset_cm: [0.0; 3] });
        let p_maya = read_p0(&maya_bytes);
        let p_ue = read_p0(&ue_bytes);
        let expected_ue = ue_convert_maya(p_maya);
        for axis in 0..3 {
            assert!((p_ue[axis] - expected_ue[axis]).abs() < 1e-4, "axis {axis}: got {} vs {}", p_ue[axis], expected_ue[axis]);
        }
        // Nose (-Y in RAGE) -> +Y forward (+10 cm); crown (+Z in RAGE) -> +Z up (+68 cm)
        assert!((p_ue[0] - 8.0).abs() < 1e-4);
        assert!((p_ue[1] - 10.0).abs() < 1e-4);
        assert!((p_ue[2] - 68.0).abs() < 1e-4);

        // Verify --abc-offset translation in output cm space
        let off = parse_offset_cm("0, -0.45, 88.75").unwrap();
        let off_bytes = strands_abc_with("u_off", &[prim], AbcOptions { space: AbcSpace::Ue, offset_cm: off });
        let p_off = read_p0(&off_bytes);
        assert!((p_off[0] - 8.0).abs() < 1e-4);
        assert!((p_off[1] - 9.55).abs() < 1e-4);
        assert!((p_off[2] - 156.75).abs() < 1e-4);

        assert!(parse_offset_cm("1,2").is_err());
        assert!(parse_offset_cm("1,abc,3").is_err());
        assert_eq!(AbcSpace::parse("UE").unwrap(), AbcSpace::Ue);
        assert_eq!(AbcSpace::parse("maya").unwrap(), AbcSpace::Maya);
        assert!(AbcSpace::parse("invalid").is_err());
    }

    #[test]
    fn strands_abc_preserves_ue5_params_and_writes_style_and_colour_metadata() {
        let hair = StrandPrim {
            name: "hair_0".into(),
            k: 2,
            positions: vec![[0.0, 0.0, 1.7], [0.0, 0.0, 1.6]],
            uv: vec![[0.5, 0.5]; 2],
            colour: vec![[0.42, 0.28, 0.12, 1.0]; 2],
            attrs: vec![("_WIDTH".into(), vec![0.0002; 2])],
            transform: None,
            extras: json!({
                "slot": "hair",
                "placeholder": "hair_test_001",
                "hairstyle_name": "Textured Crop",
                "colour_name": "Chestnut Brown",
                "colour_palette_index": 5,
                "hair_preset": "11223344",
                "colour_set": "55667788",
                "colour_root_linear": [0.42, 0.28, 0.12],
                "colour_tip_linear": [0.58, 0.40, 0.20],
            }),
        };

        let bytes = strands_abc("meta_test", &[hair]);
        assert_eq!(&bytes[..5], b"Ogawa");

        let root = read_group(&bytes, read_u64(&bytes, 8));
        let top_obj = read_group(&bytes, root[2]);
        let groom_xform = read_group(&bytes, top_obj[1]);
        // Root OXForm `.xform` -> `.userProperties`
        let root_xform_props = read_group(&bytes, groom_xform[0]);
        let root_xform_compound = read_group(&bytes, root_xform_props[0]);
        let root_user_props = read_group(&bytes, root_xform_compound[3]);
        let root_user_hdrs = String::from_utf8_lossy(read_data(&bytes, *root_user_props.last().unwrap()));
        for key in ["groom_version_major", "groom_version_minor", "sixng_hairstyle_name", "sixng_colour_name", "sixng_hair_preset", "sixng_colour_set"] {
            assert!(root_user_hdrs.contains(key), "missing root user prop {key}");
        }

        // Piece `.geom` -> `.arbGeomParams`
        let hair_xform = read_group(&bytes, groom_xform[1]);
        let hair_shape = read_group(&bytes, hair_xform[1]);
        let geom = read_group(&bytes, read_group(&bytes, hair_shape[0])[0]);
        let arb = read_group(&bytes, geom[5]);
        let arb_hdrs = String::from_utf8_lossy(read_data(&bytes, *arb.last().unwrap()));
        for key in [
            "groom_group_name",
            "groom_color",
            "groom_hairstyle_name",
            "groom_placeholder",
            "groom_colour_name",
            "groom_hair_preset",
            "groom_colour_set",
            "groom_colour_palette_index",
            "groom_colour_root_linear",
            "groom_colour_tip_linear",
        ] {
            assert!(arb_hdrs.contains(key), "missing arbGeomParam {key}");
        }

        // Check `groom_group_name` is preserved as `"hair"` (index 3: width, root_uv, group_id, group_name)
        let gname_raw = &read_data(&bytes, read_group(&bytes, arb[3])[0])[16..];
        assert_eq!(gname_raw, b"hair\0");
        // Check `groom_color` linear RGB is preserved intact (index 5: +groom_id, +groom_color)
        let gcol_raw = &read_data(&bytes, read_group(&bytes, arb[5])[0])[16..];
        let r0 = f32::from_le_bytes(gcol_raw[0..4].try_into().unwrap());
        let g0 = f32::from_le_bytes(gcol_raw[4..8].try_into().unwrap());
        let b0 = f32::from_le_bytes(gcol_raw[8..12].try_into().unwrap());
        assert!((r0 - 0.42).abs() < 1e-5 && (g0 - 0.28).abs() < 1e-5 && (b0 - 0.12).abs() < 1e-5);
        // Check `groom_hairstyle_name` (index 6) and `groom_colour_palette_index` (index 11)
        let hs_raw = &read_data(&bytes, read_group(&bytes, arb[6])[0])[16..];
        assert_eq!(hs_raw, b"Textured Crop\0");
        let pal_raw = &read_data(&bytes, read_group(&bytes, arb[11])[0])[16..];
        assert_eq!(i32::from_le_bytes(pal_raw[0..4].try_into().unwrap()), 5);
    }
}
