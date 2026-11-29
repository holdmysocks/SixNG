//! Hardware ray-traced sun/moon shadows for the 3D map via `wgpu 30` inline
//! ray queries (`EXPERIMENTAL_RAY_QUERY`).
//!
//! Zero-copy geometry architecture:
//! - Pooled `gpu_draw` geometry chunks (`G_CHUNK`) and standalone model /
//!   `map_cells` vertex & index buffers receive `BufferUsages::BLAS_INPUT` when
//!   the device supports `EXPERIMENTAL_RAY_QUERY`, allowing BLASes to build
//!   directly from `Vertex::pos` (`Float32x3` @ offset 0, stride 56 B) and
//!   `CellV::pos` (`Float32x3` @ offset 0, stride 32 B) with zero vertex copies.
//! - Each model builds one BLAS once on first frame seen; each mid/far
//!   `CellGpu` builds one BLAS per active `PASS_OPAQUE` visibility group.
//! - A single scene TLAS (`MAX_TLAS_INSTANCES = 16_384`) is rebuilt only when
//!   the active caster set or instance transforms change (`~0.6 ms` warm on
//!   RTX 4080; `0.0 ms` when stationary/orbiting).
//! - Non-RT GPUs (or DX12 without DXC SM 6.5+, or `SIXNG_SHADOWS=csm`) skip
//!   this path completely and fall back to the 4-cascade CSM pass unchanged.

use crate::render3d::{CellGpu, GpuModel};
use eframe::egui_wgpu::wgpu;
use glam::Vec3;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum TLAS instances per frame.
pub const MAX_TLAS_INSTANCES: u32 = 16_384;
/// Frames an unseen BLAS stays cached before being reclaimed (~10 s at 60 fps)
/// so turning 180° and back reuses BLASes with zero rebuild cost.
const PRUNE_FRAMES: u64 = 600;
/// Maximum new BLASes built in a single frame (nearest camera first) so fast
/// streaming bursts never cause a frame-time hitch.
const MAX_BLAS_BUILDS_PER_FRAME: usize = 24;

static NEXT_RT_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a unique non-zero RT cache ID for a `GpuModel` or `CellGpu`.
pub fn next_id() -> u64 {
    NEXT_RT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Whether `device` has hardware ray-query support enabled.
pub fn supported(device: &wgpu::Device) -> bool {
    device
        .features()
        .contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
}

/// Whether RT sun shadows are enabled by environment defaults.
///
/// Defaults to `true` on RT-capable GPUs. Set `SIXNG_SHADOWS=csm` (or
/// `SIXNG_SHADOWS=map` or `SIXNG_RT_SHADOWS=0`) to force classic CSM.
pub fn enabled_by_env() -> bool {
    if let Ok(v) = std::env::var("SIXNG_RT_SHADOWS") {
        let v = v.trim();
        if v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") {
            return false;
        }
    }
    if let Ok(v) = std::env::var("SIXNG_SHADOWS") {
        let v = v.trim();
        if v.eq_ignore_ascii_case("csm") || v.eq_ignore_ascii_case("map") {
            return false;
        }
    }
    true
}

/// Convert a column-major 4x4 matrix (`Mat4::to_cols_array_2d()`) into the
/// row-major 3x4 affine transform expected by [`wgpu::TlasInstance`].
#[inline]
pub fn mat4_to_tlas_3x4(m: &[[f32; 4]; 4]) -> [f32; 12] {
    [
        m[0][0], m[1][0], m[2][0], m[3][0],
        m[0][1], m[1][1], m[2][1], m[3][1],
        m[0][2], m[1][2], m[2][2], m[3][2],
    ]
}

/// Pure translation row-major 3x4 affine transform for [`wgpu::TlasInstance`].
#[inline]
pub fn translation_tlas_3x4(t: [f32; 3]) -> [f32; 12] {
    [
        1.0, 0.0, 0.0, t[0],
        0.0, 1.0, 0.0, t[1],
        0.0, 0.0, 1.0, t[2],
    ]
}

/// Patch `shader.wgsl` (or `gpu_draw::shader(...)` output) to add inline
/// hardware RT sun/moon shadows at `@group(3) @binding(0)` when
/// `SH.params.x > 1.5`, while keeping the CSM path intact at `SH.params.x == 1.0`.
pub fn patch_shader(src: &str) -> Option<String> {
    let mut s = src.replace("\r\n", "\n");
    let anchor_bind = "@group(0) @binding(14) var samp_shadow: sampler_comparison;";
    let anchor_fn = "fn sun_shadow_n(p: vec3<f32>, n: vec3<f32>, ndl: f32, px: vec2<f32>) -> f32 {\n    if (!hdr() || SH.params.x < 0.5) { return 1.0; }";
    if !s.contains(anchor_bind) || !s.contains(anchor_fn) {
        eprintln!("[map3d] hardware RT shadows: off (shader hook not found)");
        return None;
    }
    s = s.replacen(
        anchor_bind,
        &format!("{anchor_bind}\n@group(3) @binding(0) var RT_TLAS: acceleration_structure;"),
        1,
    );
    let rt_body = "\
fn sun_shadow_n(p: vec3<f32>, n: vec3<f32>, ndl: f32, px: vec2<f32>) -> f32 {
    if (!hdr() || SH.params.x < 0.5) { return 1.0; }
    if (SH.params.x > 1.5) {
        if (ndl <= 0.0) { return 0.0; }
        let sun_len = length(F.sun_dir.xyz);
        if (sun_len < 1e-5) { return 1.0; }
        let sun_dir = F.sun_dir.xyz / sun_len;
        let dist = length(p - F.cam_pos.xyz);
        let bias = max(0.08, dist * 0.0005) + (1.0 - ndl) * 0.14;
        let n_ok = all(n == n) && dot(n, n) > 1e-8;
        let ns = select(vec3<f32>(0.0, 1.0, 0.0), n, n_ok);
        let org = p + ns * bias + sun_dir * (bias * 0.35);
        if (!all(org == org) || !all(sun_dir == sun_dir)) { return 1.0; }
        // 0x05u = RAY_FLAG_FORCE_OPAQUE (0x01) | RAY_FLAG_TERMINATE_ON_FIRST_HIT (0x04)
        var rq: ray_query;
        rayQueryInitialize(&rq, RT_TLAS, RayDesc(0x05u, 0xFFu, 0.001, 4500.0, org, sun_dir));
        rayQueryProceed(&rq);
        return select(1.0, 0.0, rayQueryGetCommittedIntersection(&rq).kind != 0u);
    }";
    s = s.replacen(anchor_fn, rt_body, 1);
    Some(format!("enable wgpu_ray_query;\n{s}"))
}

struct CachedBlas {
    /// `None` caches that this model/group has zero opaque shadow-caster geometry.
    blas: Option<wgpu::Blas>,
    last_seen: u64,
}

/// Manages per-model & per-cell BLASes and the scene-wide TLAS for inline RT
/// sun/moon shadows.
pub struct RtScene {
    pub bgl: wgpu::BindGroupLayout,
    pub bg: wgpu::BindGroup,
    tlas: wgpu::Tlas,
    model_blases: HashMap<u64, CachedBlas>,
    cell_blases: HashMap<(u64, u16), CachedBlas>,
    frame: u64,
    prev_instances: usize,
    last_scene_hash: u64,
    pub stats_blases: usize,
    pub stats_instances: usize,
    pub stats_rebuilds: u64,
}

impl RtScene {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rt shadow tlas"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::AccelerationStructure {
                    vertex_return: false,
                },
                count: None,
            }],
        });
        let tlas = device.create_tlas(&wgpu::CreateTlasDescriptor {
            label: Some("map3d shadow tlas"),
            max_instances: MAX_TLAS_INSTANCES,
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        });
        // Build the initial empty TLAS once so RT_TLAS is always valid from frame 0.
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("rt shadow init tlas"),
        });
        enc.build_acceleration_structures(std::iter::empty(), std::iter::once(&tlas));
        queue.submit(Some(enc.finish()));
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rt shadow tlas bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: tlas.as_binding(),
            }],
        });
        Self {
            bgl,
            bg,
            tlas,
            model_blases: HashMap::new(),
            cell_blases: HashMap::new(),
            frame: 0,
            prev_instances: 0,
            last_scene_hash: 0,
            stats_blases: 0,
            stats_instances: 0,
            stats_rebuilds: 0,
        }
    }

    /// Synchronize BLASes and the scene TLAS with the current frame's models
    /// and active mid/far map cells. No-ops when the caster set is unchanged.
    pub fn sync(
        &mut self,
        device: &wgpu::Device,
        enc: &mut wgpu::CommandEncoder,
        models: &[&GpuModel],
        cells: &[(std::sync::Arc<CellGpu>, Vec<u16>)],
        eye: Vec3,
    ) {
        self.frame = self.frame.wrapping_add(1);
        let f = self.frame;

        // Fast scene hash: if no model/instance/active-cell changed, skip TLAS rebuild completely.
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for &gm in models {
            if gm.n_normal() == 0 || gm.rt_transforms.is_empty() {
                continue;
            }
            gm.rt_id.hash(&mut h);
            gm.inst_ver.hash(&mut h);
            gm.rt_transforms.len().hash(&mut h);
        }
        for (c, active) in cells {
            c.rt_id.hash(&mut h);
            for &g in active {
                g.hash(&mut h);
            }
        }
        let scene_hash = h.finish();

        // 1. Collect and build any missing model/cell BLASes.
        struct PendingGeo {
            size: wgpu::BlasTriangleGeometrySizeDescriptor,
            vb: wgpu::Buffer,
            first_vertex: u32,
            vertex_stride: u64,
            ib: wgpu::Buffer,
            first_index: u32,
        }
        enum PendingKey {
            Model(u64),
            Cell(u64, u16),
        }
        let mut candidates: Vec<(f32, PendingKey, Vec<PendingGeo>)> = Vec::new();
        let v_stride = std::mem::size_of::<crate::glb::Vertex>() as u64;
        let cv_stride = std::mem::size_of::<crate::cells::CellV>() as u64;

        for &gm in models {
            if gm.n_normal() == 0 || gm.rt_transforms.is_empty() || gm.rt_n_verts == 0 {
                continue;
            }
            if let Some(entry) = self.model_blases.get_mut(&gm.rt_id) {
                entry.last_seen = f;
                continue;
            }
            // Skip skinned models (rest-pose BLAS would mismatch posed geometry).
            if gm.meshes.iter().any(|m| m.skinned) {
                self.model_blases.insert(
                    gm.rt_id,
                    CachedBlas {
                        blas: None,
                        last_seen: f,
                    },
                );
                continue;
            }
            let first_v = gm.base_vertex.max(0) as u32;
            let mut geos = Vec::new();
            for me in &gm.meshes {
                if !me.visible
                    || me.n_idx < 3
                    || me.n_idx % 3 != 0
                    || gm.mat_decal[me.material].is_some()
                    || gm.mat_alpha[me.material] == 2
                    || matches!(gm.mat_class[me.material], 5 | 6 | 8)
                {
                    continue;
                }
                let first_i = (me.ib_range.start / 4) as u32;
                let v_end = (first_v as u64 + gm.rt_n_verts as u64) * v_stride;
                let i_end = (first_i as u64 + me.n_idx as u64) * 4;
                if v_end > me.vb.size() || i_end > me.ib.size() {
                    continue;
                }
                geos.push(PendingGeo {
                    size: wgpu::BlasTriangleGeometrySizeDescriptor {
                        vertex_format: wgpu::VertexFormat::Float32x3,
                        vertex_count: gm.rt_n_verts,
                        index_format: Some(wgpu::IndexFormat::Uint32),
                        index_count: Some(me.n_idx),
                        flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
                    },
                    vb: me.vb.clone(),
                    first_vertex: first_v,
                    vertex_stride: v_stride,
                    ib: me.ib.clone(),
                    first_index: first_i,
                });
            }
            if geos.is_empty() {
                self.model_blases.insert(
                    gm.rt_id,
                    CachedBlas {
                        blas: None,
                        last_seen: f,
                    },
                );
                continue;
            }
            let d2 = gm
                .rt_transforms
                .iter()
                .map(|x| Vec3::new(x[3], x[7], x[11]).distance_squared(eye))
                .fold(f32::INFINITY, f32::min);
            candidates.push((d2, PendingKey::Model(gm.rt_id), geos));
        }

        for (cell, active) in cells {
            if cell.n_verts == 0 {
                continue;
            }
            let c_d2 = Vec3::from(cell.origin).distance_squared(eye);
            for &gidx in active {
                let key = (cell.rt_id, gidx);
                if let Some(entry) = self.cell_blases.get_mut(&key) {
                    entry.last_seen = f;
                    continue;
                }
                let v_end = cell.n_verts as u64 * cv_stride;
                if v_end > cell.vb.size() {
                    self.cell_blases.insert(
                        key,
                        CachedBlas {
                            blas: None,
                            last_seen: f,
                        },
                    );
                    continue;
                }
                let mut geos = Vec::new();
                for b in &cell.batches {
                    if b.group != gidx
                        || b.pass != crate::cells::PASS_OPAQUE
                        || b.count < 3
                        || b.count % 3 != 0
                    {
                        continue;
                    }
                    let i_end = (b.first as u64 + b.count as u64) * 4;
                    if i_end > cell.ib.size() {
                        continue;
                    }
                    geos.push(PendingGeo {
                        size: wgpu::BlasTriangleGeometrySizeDescriptor {
                            vertex_format: wgpu::VertexFormat::Float32x3,
                            vertex_count: cell.n_verts,
                            index_format: Some(wgpu::IndexFormat::Uint32),
                            index_count: Some(b.count),
                            flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
                        },
                        vb: cell.vb.clone(),
                        first_vertex: 0,
                        vertex_stride: cv_stride,
                        ib: cell.ib.clone(),
                        first_index: b.first,
                    });
                }
                if geos.is_empty() {
                    self.cell_blases.insert(
                        key,
                        CachedBlas {
                            blas: None,
                            last_seen: f,
                        },
                    );
                    continue;
                }
                candidates.push((c_d2, PendingKey::Cell(cell.rt_id, gidx), geos));
            }
        }

        let deferred_remaining = candidates.len() > MAX_BLAS_BUILDS_PER_FRAME;
        if deferred_remaining {
            candidates.select_nth_unstable_by(MAX_BLAS_BUILDS_PER_FRAME, |a, b| {
                a.0.total_cmp(&b.0)
            });
            candidates.truncate(MAX_BLAS_BUILDS_PER_FRAME);
        }
        let pending: Vec<(PendingKey, wgpu::Blas, Vec<PendingGeo>)> = candidates
            .into_iter()
            .map(|(_, key, geos)| {
                let label = match key {
                    PendingKey::Model(_) => Some("model shadow blas"),
                    PendingKey::Cell(_, _) => Some("cell shadow blas"),
                };
                let size_descs: Vec<_> = geos.iter().map(|g| g.size.clone()).collect();
                let blas = device.create_blas(
                    &wgpu::CreateBlasDescriptor {
                        label,
                        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                    },
                    wgpu::BlasGeometrySizeDescriptors::Triangles {
                        descriptors: size_descs,
                    },
                );
                (key, blas, geos)
            })
            .collect();

        let need_tlas = !pending.is_empty() || scene_hash != self.last_scene_hash;
        if !need_tlas {
            self.maybe_prune(f);
            return;
        }

        // Insert newly created BLASes into caches before building TLAS so TLAS can reference them
        // in the same `enc.build_acceleration_structures(blases, tlas)` call.
        for (key, blas, _) in &pending {
            let cached = CachedBlas {
                blas: Some(blas.clone()),
                last_seen: f,
            };
            match *key {
                PendingKey::Model(id) => {
                    self.model_blases.insert(id, cached);
                }
                PendingKey::Cell(id, g) => {
                    self.cell_blases.insert((id, g), cached);
                }
            }
        }

        // 2. Gather TLAS instances (nearest first if over MAX_TLAS_INSTANCES).
        let mut insts: Vec<(f32, wgpu::TlasInstance)> = Vec::new();
        for &gm in models {
            if gm.n_normal() == 0 || gm.rt_transforms.is_empty() {
                continue;
            }
            let Some(Some(blas)) = self.model_blases.get(&gm.rt_id).map(|e| &e.blas) else {
                continue;
            };
            let custom = (gm.rt_id as u32) & 0x00FF_FFFF;
            for &xform in &gm.rt_transforms {
                let pos = Vec3::new(xform[3], xform[7], xform[11]);
                let d2 = pos.distance_squared(eye);
                insts.push((d2, wgpu::TlasInstance::new(blas, xform, custom, 0x01)));
            }
        }
        for (cell, active) in cells {
            let xform = translation_tlas_3x4(cell.origin);
            let cpos = Vec3::from(cell.origin);
            let d2 = cpos.distance_squared(eye);
            for &gidx in active {
                if let Some(Some(blas)) = self.cell_blases.get(&(cell.rt_id, gidx)).map(|e| &e.blas)
                {
                    let custom = (cell.rt_id as u32) & 0x00FF_FFFF;
                    insts.push((d2, wgpu::TlasInstance::new(blas, xform, custom, 0x02)));
                }
            }
        }
        if insts.len() > MAX_TLAS_INSTANCES as usize {
            insts.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            insts.truncate(MAX_TLAS_INSTANCES as usize);
        }

        let n = insts.len();
        for (i, (_, ti)) in insts.into_iter().enumerate() {
            self.tlas[i] = Some(ti);
        }
        for i in n..self.prev_instances {
            self.tlas[i] = None;
        }
        self.prev_instances = n;
        // If more unseen BLASes remain beyond MAX_BLAS_BUILDS_PER_FRAME, clear
        // `last_scene_hash` so the next frame smoothly picks up the next batch.
        self.last_scene_hash = if deferred_remaining { 0 } else { scene_hash };
        self.stats_instances = n;
        self.stats_rebuilds += 1;
        self.stats_blases = self.model_blases.values().filter(|e| e.blas.is_some()).count()
            + self.cell_blases.values().filter(|e| e.blas.is_some()).count();

        // 3. Record BLAS + TLAS build on the frame's CommandEncoder.
        let build_entries: Vec<wgpu::BlasBuildEntry<'_>> = pending
            .iter()
            .map(|(_, blas, geos)| wgpu::BlasBuildEntry {
                blas,
                geometry: wgpu::BlasGeometries::TriangleGeometries(
                    geos.iter()
                        .map(|g| wgpu::BlasTriangleGeometry {
                            size: &g.size,
                            vertex_buffer: &g.vb,
                            first_vertex: g.first_vertex,
                            vertex_stride: g.vertex_stride,
                            index_buffer: Some(&g.ib),
                            first_index: Some(g.first_index),
                            transform_buffer: None,
                            transform_buffer_offset: None,
                        })
                        .collect(),
                ),
            })
            .collect();
        enc.build_acceleration_structures(build_entries.iter(), std::iter::once(&self.tlas));
        self.maybe_prune(f);
    }

    fn maybe_prune(&mut self, f: u64) {
        if f % 60 != 0 {
            return;
        }
        self.model_blases
            .retain(|_, e| f.saturating_sub(e.last_seen) <= PRUNE_FRAMES);
        self.cell_blases
            .retain(|_, e| f.saturating_sub(e.last_seen) <= PRUNE_FRAMES);
        self.stats_blases = self.model_blases.values().filter(|e| e.blas.is_some()).count()
            + self.cell_blases.values().filter(|e| e.blas.is_some()).count();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Mat4;

    #[test]
    fn tlas_3x4_transposes_glam_mat4() {
        let m = Mat4::from_scale_rotation_translation(
            Vec3::new(2.0, 3.0, 4.0),
            glam::Quat::IDENTITY,
            Vec3::new(10.0, 20.0, 30.0),
        );
        assert_eq!(
            mat4_to_tlas_3x4(&m.to_cols_array_2d()),
            [
                2.0, 0.0, 0.0, 10.0,
                0.0, 3.0, 0.0, 20.0,
                0.0, 0.0, 4.0, 30.0,
            ]
        );
    }

    #[test]
    fn patched_shaders_validate_with_naga_ray_query() {
        let base = format!(
            "{}\n{}",
            include_str!("atmo_common.wgsl"),
            include_str!("shader.wgsl")
        );
        let rt_base = patch_shader(&base).expect("patch_shader on base shader.wgsl");
        let caps = naga::valid::Capabilities::RAY_QUERY
            | naga::valid::Capabilities::TEXTURE_AND_SAMPLER_BINDING_ARRAY
            | naga::valid::Capabilities::TEXTURE_AND_SAMPLER_BINDING_ARRAY_NON_UNIFORM_INDEXING;
        let module = naga::front::wgsl::parse_str(&rt_base).expect("parse rt base wgsl");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), caps)
            .validate(&module)
            .expect("validate rt base wgsl");

        let gd = crate::gpu_draw::shader(
            include_str!("atmo_common.wgsl"),
            include_str!("shader.wgsl"),
        )
        .expect("gpu_draw::shader");
        let rt_gd = patch_shader(&gd).expect("patch_shader on gpu_draw shader");
        let gd_module = naga::front::wgsl::parse_str(&rt_gd).expect("parse rt gpu_draw wgsl");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), caps)
            .validate(&gd_module)
            .expect("validate rt gpu_draw wgsl");
    }
}
