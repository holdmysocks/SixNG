//! Hardware ray-traced shadows, reflections, and ambient occlusion via
//! `wgpu 30` inline ray queries (`EXPERIMENTAL_RAY_QUERY`).
//!
//! Zero-copy + GPU-skinned geometry architecture:
//! - Rigid models (`!skinned`), pooled `gpu_draw` geometry chunks (`G_CHUNK`),
//!   and `map_cells` build BLASes directly from `Vertex::pos` (`Float32x3` @
//!   offset 0, stride 88 B) and `CellV::pos` (`Float32x3` @ offset 0, stride
//!   32 B) via `BufferUsages::BLAS_INPUT` with zero vertex copies.
//! - Skinned Model Viewer models (posed characters, animals, vehicles with
//!   open doors/hoods/steered wheels) run a lightweight WGSL compute skinning
//!   pass (`SKIN_WGSL`) into a per-model `STORAGE | BLAS_INPUT` position buffer
//!   and rebuild their BLAS only when `joints_ver` changes (`0.0 ms` while
//!   orbiting or stationary).
//! - A single scene TLAS (`MAX_TLAS_INSTANCES = 16_384`) is rebuilt only when
//!   the active caster set, visibility mask, joint pose, or instance transforms
//!   change.
//! - Non-RT GPUs (or DX12 without DXC SM 6.5+, or `SIXNG_SHADOWS=csm`/`map`)
//!   skip this path completely and fall back to CSM / `t_sun_map` + screen-space
//!   occlusion unchanged.

use crate::render3d::{CellGpu, GpuModel, Look};
use eframe::egui_wgpu::wgpu;
use glam::Vec3;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use wgpu::util::DeviceExt;

const _: () = assert!(std::mem::size_of::<crate::glb::Vertex>() == 88);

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

/// Whether RT lighting/shadows are enabled by environment defaults.
///
/// Defaults to `true` on RT-capable GPUs. Set `SIXNG_SHADOWS=csm` (or
/// `SIXNG_SHADOWS=map` or `SIXNG_RT_SHADOWS=0`) to force classic shadow maps.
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

/// Compute shader that evaluates the exact 4-bone skinning of `glb::Vertex`
/// (stride 88 B = 22 `u32` words; `pos` at words 0..3, `joints` u16x4 at words
/// 15..17, `weights` unorm8x4 at word 17) into tightly-packed `[f32; 3]`
/// positions (`12 B/vert`) for live posed hardware RT BLAS builds.
pub const SKIN_WGSL: &str = r#"
struct SkinU {
    vert_count: u32,
    first_vert: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<storage, read> src_vb: array<u32>;
@group(0) @binding(1) var<storage, read> joints: array<mat4x4<f32>>;
@group(0) @binding(2) var<storage, read_write> out_pos: array<f32>;
@group(0) @binding(3) var<uniform> u: SkinU;

@compute @workgroup_size(64)
fn cs_skin(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x;
    if (i >= u.vert_count) {
        return;
    }
    let base = (u.first_vert + i) * 22u;
    let p = vec3<f32>(
        bitcast<f32>(src_vb[base]),
        bitcast<f32>(src_vb[base + 1u]),
        bitcast<f32>(src_vb[base + 2u]),
    );
    let j01 = src_vb[base + 15u];
    let j23 = src_vb[base + 16u];
    let j = vec4<u32>(j01 & 0xffffu, j01 >> 16u, j23 & 0xffffu, j23 >> 16u);
    let w = unpack4x8unorm(src_vb[base + 17u]);

    let n = arrayLength(&joints);
    var sk = mat4x4<f32>(vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0));
    var tw = 0.0;
    for (var k = 0u; k < 4u; k = k + 1u) {
        let wk = w[k];
        let jk = j[k];
        if (wk > 0.0 && jk < n) {
            sk = sk + joints[jk] * wk;
            tw = tw + wk;
        }
    }
    var wp = p;
    if (tw >= 0.001) {
        sk = sk * (1.0 / tw);
        // Zero vehicle lamp glow carried in the bottom row (matching shader.wgsl::mesh_vertex).
        sk[0].w = 0.0;
        sk[1].w = 0.0;
        sk[2].w = 0.0;
        wp = (sk * vec4<f32>(p, 1.0)).xyz;
    }
    let o = i * 3u;
    out_pos[o] = wp.x;
    out_pos[o + 1u] = wp.y;
    out_pos[o + 2u] = wp.z;
}
"#;

/// Patch `shader.wgsl` (or `gpu_draw::shader(...)` output) to add inline
/// hardware RT queries at `@group(3) @binding(0..1)` when `SH.params.x > 1.5`:
/// - Map 3D (`hdr()`): inline hardware RT sun/moon shadows (`sun_shadow_n`).
/// - Model Viewer (`!hdr()`): 4-tap stratified Vogel-disk soft-penumbra sun
///   shadows (`model_sun_shadow_n`, `model_ground_shadow`, `model_hair_body_shadow`),
///   colored glossy/clearcoat/glass RT self-reflections (`model_rt_env` via
///   `RT_MATS`), and 4-ray stratified cosine-weighted hemisphere RT AO
///   (`screen_occlusion`).
pub fn patch_shader(src: &str) -> Option<String> {
    let mut s = src.replace("\r\n", "\n");
    let anchor_bind = "@group(0) @binding(14) var samp_shadow: sampler_comparison;";
    let anchor_map_sh = "fn sun_shadow_n(p: vec3<f32>, n: vec3<f32>, ndl: f32, px: vec2<f32>) -> f32 {\n    if (!hdr() || SH.params.x < 0.5) { return 1.0; }";
    let anchor_refl = "fn reflection_blocked(clip: vec4<f32>, wp: vec3<f32>, r: vec3<f32>) -> f32 {\n    if (F.light_vp[3][3] == 0.0) { return 0.0; }";
    let anchor_occ = "fn screen_occlusion(clip: vec4<f32>, wp: vec3<f32>, n: vec3<f32>) -> f32 {\n    if (F.light_vp[3][3] == 0.0) { return 1.0; }";
    let anchor_mv_sh = "fn model_sun_shadow_n(wp: vec3<f32>, n: vec3<f32>, ndl: f32, px: vec2<f32>, dx: vec3<f32>, dy: vec3<f32>) -> f32 {\n    return model_sun_shadow(wp, dx, dy);\n}";
    let anchor_mv_gnd = "fn model_ground_shadow(wp: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>, px: vec2<f32>) -> f32 {\n    return model_sun_shadow(wp, dx, dy);\n}";
    let anchor_mv_hair = "fn model_hair_body_shadow(wp: vec3<f32>, px: vec2<f32>) -> f32 {\n    return 1.0;\n}";
    let anchor_mv_env = "fn model_rt_env(clip: vec4<f32>, wp: vec3<f32>, n: vec3<f32>, gn: vec3<f32>, r: vec3<f32>, env: vec3<f32>, albedo: vec3<f32>, amb_d: vec3<f32>, rough: f32) -> vec3<f32> {\n    let occ_w = smoothstep(0.25, 0.55, rough);\n    if (occ_w > 0.0) {\n        return mix(env, albedo * amb_d, reflection_blocked(clip, wp + n * 0.002, r) * occ_w);\n    }\n    return env;\n}";

    if !s.contains(anchor_bind)
        || !s.contains(anchor_map_sh)
        || !s.contains(anchor_refl)
        || !s.contains(anchor_occ)
        || !s.contains(anchor_mv_sh)
        || !s.contains(anchor_mv_gnd)
        || !s.contains(anchor_mv_hair)
        || !s.contains(anchor_mv_env)
    {
        eprintln!("[rt] hardware RT: off (shader hook not found)");
        return None;
    }

    let rt_helpers = format!(
        "{anchor_bind}\n\
@group(3) @binding(0) var RT_TLAS: acceleration_structure;\n\
@group(3) @binding(1) var<storage, read> RT_MATS: array<vec4<f32>>;\n\
\n\
fn rt_onb_t(n: vec3<f32>) -> vec3<f32> {{\n\
    let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.y) < 0.9);\n\
    return normalize(cross(up, n));\n\
}}\n\
\n\
fn rt_pcg(v_in: u32) -> u32 {{\n\
    var s = v_in * 747796405u + 2891336453u;\n\
    let w = ((s >> ((s >> 28u) + 4u)) ^ s) * 277803737u;\n\
    return (w >> 22u) ^ w;\n\
}}\n\
\n\
fn rt_hash01(px: vec2<f32>, salt: u32) -> f32 {{\n\
    let p = vec2<u32>(vec2<i32>(floor(px)));\n\
    let fr = u32(max(F.frame.w, 0.0));\n\
    let h = rt_pcg(p.x ^ rt_pcg(p.y ^ rt_pcg(fr * 1664525u + salt * 1013904223u)));\n\
    return f32(h & 0x00FFFFFFu) * (1.0 / 16777216.0);\n\
}}\n\
\n\
fn rt_vogel_sun(sun_dir: vec3<f32>, px: vec2<f32>, tap: u32, n_taps: f32) -> vec3<f32> {{\n\
    let phi0 = rt_hash01(px, 1u) * 6.2831853;\n\
    let rj = rt_hash01(px, 17u + tap * 7u);\n\
    let r = sqrt(clamp((f32(tap) + 0.5 + (rj - 0.5) * 0.5) / n_taps, 0.01, 1.0)) * 0.0095;\n\
    let ang = phi0 + f32(tap) * 2.39996323;\n\
    let t = rt_onb_t(sun_dir);\n\
    let b = cross(sun_dir, t);\n\
    return normalize(sun_dir + (t * cos(ang) + b * sin(ang)) * r);\n\
}}\n\
\n\
fn rt_cone_dir(dir: vec3<f32>, px: vec2<f32>, tap: u32, n_taps: f32, spread: f32) -> vec3<f32> {{\n\
    let phi0 = rt_hash01(px, 53u) * 6.2831853;\n\
    let rj = rt_hash01(px, 71u + tap * 11u);\n\
    let r = sqrt(clamp((f32(tap) + 0.5 + (rj - 0.5) * 0.5) / n_taps, 0.01, 1.0)) * spread;\n\
    let ang = phi0 + f32(tap) * 2.39996323;\n\
    let t = rt_onb_t(dir);\n\
    let b = cross(dir, t);\n\
    return normalize(dir + (t * cos(ang) + b * sin(ang)) * r);\n\
}}"
    );
    s = s.replacen(anchor_bind, &rt_helpers, 1);

    let rt_map_sh = "\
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
    s = s.replacen(anchor_map_sh, rt_map_sh, 1);

    let rt_refl = "\
fn reflection_blocked(clip: vec4<f32>, wp: vec3<f32>, r: vec3<f32>) -> f32 {
    if (!hdr() && SH.params.x > 1.5) {
        let r_ok = all(r == r) && dot(r, r) > 1e-8;
        if (!r_ok || !all(wp == wp)) { return 0.0; }
        let rd = normalize(r);
        let org = wp + rd * 0.004;
        var rq: ray_query;
        rayQueryInitialize(&rq, RT_TLAS, RayDesc(0x05u, 0xFFu, 0.004, 16.0, org, rd));
        rayQueryProceed(&rq);
        return select(0.0, 1.0, rayQueryGetCommittedIntersection(&rq).kind != 0u);
    }
    if (F.light_vp[3][3] == 0.0) { return 0.0; }";
    s = s.replacen(anchor_refl, rt_refl, 1);

    let rt_occ = "\
fn screen_occlusion(clip: vec4<f32>, wp: vec3<f32>, n: vec3<f32>) -> f32 {
    if (!hdr() && SH.params.x > 1.5) {
        let n_ok = all(n == n) && dot(n, n) > 1e-8;
        if (!n_ok || !all(wp == wp)) { return 1.0; }
        let ns = normalize(n);
        let t = rt_onb_t(ns);
        let b = cross(ns, t);
        let dist = length(wp - F.cam_pos.xyz);
        let max_t = clamp(SH.params.z, 0.35, 3.0);
        let org = wp + ns * max(0.008, dist * 0.0014);
        let phi0 = rt_hash01(clip.xy, 31u) * 6.2831853;
        var open = 0.0;
        for (var k = 0u; k < 8u; k = k + 1u) {
            let j0 = rt_hash01(clip.xy, 101u + k * 13u);
            let u0 = clamp((f32(k) + 0.5 + (j0 - 0.5) * 0.5) * 0.125, 0.01, 0.90);
            let sin_th = sqrt(u0);
            let cos_th = sqrt(max(1.0 - u0, 0.0));
            let phi = phi0 + f32(k) * 2.39996323;
            let rd = normalize(t * (sin_th * cos(phi)) + b * (sin_th * sin(phi)) + ns * cos_th);
            var rq: ray_query;
            rayQueryInitialize(&rq, RT_TLAS, RayDesc(0x01u, 0xFFu, 0.012, max_t, org, rd));
            rayQueryProceed(&rq);
            let hit = rayQueryGetCommittedIntersection(&rq);
            if (hit.kind == 0u) {
                open = open + 1.0;
            } else {
                open = open + smoothstep(0.0, max_t, hit.t) * 0.72;
            }
        }
        return clamp(open * 0.125, 0.16, 1.0);
    }
    if (F.light_vp[3][3] == 0.0) { return 1.0; }";
    s = s.replacen(anchor_occ, rt_occ, 1);

    let rt_mv_sh = "\
fn model_sun_shadow_n(wp: vec3<f32>, n: vec3<f32>, ndl: f32, px: vec2<f32>, dx: vec3<f32>, dy: vec3<f32>) -> f32 {
    if (hdr() || SH.params.x < 1.5) { return model_sun_shadow(wp, dx, dy); }
    if (ndl <= 0.0) { return 0.0; }
    let sun_len = length(F.sun_dir.xyz);
    if (sun_len < 1e-5) { return 1.0; }
    let base_dir = F.sun_dir.xyz / sun_len;
    let n_ok = all(n == n) && dot(n, n) > 1e-8;
    let ns = select(vec3<f32>(0.0, 1.0, 0.0), normalize(n), n_ok);
    let gn_c = cross(dx, dy);
    let gn_ok = dot(gn_c, gn_c) > 1.0e-18 && all(gn_c == gn_c);
    let gn_u = select(ns, normalize(gn_c), gn_ok);
    let gn = select(-gn_u, gn_u, dot(gn_u, ns) >= 0.0);
    let dist = length(wp - F.cam_pos.xyz);
    let g_ndl = max(dot(gn, base_dir), 0.0);
    let g_bias = max(0.008, dist * 0.0014) + (1.0 - g_ndl) * 0.020;
    let org = wp + gn * g_bias + ns * ((1.0 - ndl) * 0.012) + base_dir * 0.004;
    if (!all(org == org) || !all(base_dir == base_dir)) { return 1.0; }
    var lit = 0.0;
    for (var k = 0u; k < 8u; k = k + 1u) {
        let sun_dir = rt_vogel_sun(base_dir, px, k, 8.0);
        var rq: ray_query;
        rayQueryInitialize(&rq, RT_TLAS, RayDesc(0x05u, 0xFFu, 0.006, 150.0, org, sun_dir));
        rayQueryProceed(&rq);
        lit = lit + select(1.0, 0.0, rayQueryGetCommittedIntersection(&rq).kind != 0u);
    }
    let rt_vis = lit * 0.125;
    if (SH.params.w > 0.5) {
        return min(rt_vis, model_sun_shadow(wp, dx, dy));
    }
    return rt_vis;
}";
    s = s.replacen(anchor_mv_sh, rt_mv_sh, 1);

    let rt_mv_gnd = "\
fn model_ground_shadow(wp: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>, px: vec2<f32>) -> f32 {
    if (hdr() || SH.params.x < 1.5) { return model_sun_shadow(wp, dx, dy); }
    let sun_len = length(F.sun_dir.xyz);
    if (sun_len < 1e-5 || F.sun_dir.y <= 0.02) { return 1.0; }
    let base_dir = F.sun_dir.xyz / sun_len;
    let org = wp + vec3<f32>(0.0, 0.004, 0.0);
    if (!all(org == org) || !all(base_dir == base_dir)) { return 1.0; }
    var lit = 0.0;
    for (var k = 0u; k < 8u; k = k + 1u) {
        let sun_dir = rt_vogel_sun(base_dir, px, k, 8.0);
        var rq: ray_query;
        rayQueryInitialize(&rq, RT_TLAS, RayDesc(0x05u, 0xFFu, 0.001, 150.0, org, sun_dir));
        rayQueryProceed(&rq);
        lit = lit + select(1.0, 0.0, rayQueryGetCommittedIntersection(&rq).kind != 0u);
    }
    let rt_vis = lit * 0.125;
    if (SH.params.w > 0.5) {
        return min(rt_vis, model_sun_shadow(wp, dx, dy));
    }
    return rt_vis;
}";
    s = s.replacen(anchor_mv_gnd, rt_mv_gnd, 1);

    let rt_mv_hair = "\
fn model_hair_body_shadow(wp: vec3<f32>, px: vec2<f32>) -> f32 {
    if (hdr() || SH.params.x < 1.5) { return 1.0; }
    let sun_len = length(F.sun_dir.xyz);
    if (sun_len < 1e-5) { return 1.0; }
    let base_dir = F.sun_dir.xyz / sun_len;
    let org = wp + base_dir * 0.008;
    if (!all(org == org) || !all(base_dir == base_dir)) { return 1.0; }
    var lit = 0.0;
    for (var k = 0u; k < 8u; k = k + 1u) {
        let sun_dir = rt_vogel_sun(base_dir, px, k, 8.0);
        var rq: ray_query;
        rayQueryInitialize(&rq, RT_TLAS, RayDesc(0x05u, 0xFFu, 0.002, 150.0, org, sun_dir));
        rayQueryProceed(&rq);
        lit = lit + select(1.0, 0.0, rayQueryGetCommittedIntersection(&rq).kind != 0u);
    }
    return lit * 0.125;
}";
    s = s.replacen(anchor_mv_hair, rt_mv_hair, 1);

    let rt_mv_env = "\
fn model_rt_env(clip: vec4<f32>, wp: vec3<f32>, n: vec3<f32>, gn: vec3<f32>, r: vec3<f32>, env: vec3<f32>, albedo: vec3<f32>, amb_d: vec3<f32>, rough: f32) -> vec3<f32> {
    if (!hdr() && SH.params.x > 1.5) {
        let r_ok = all(r == r) && dot(r, r) > 1e-8;
        let gn_ok = all(gn == gn) && dot(gn, gn) > 1e-8;
        if (!r_ok || !gn_ok || !all(wp == wp)) { return env; }
        let gns = normalize(gn);
        let r0 = normalize(r);
        let dist = length(wp - F.cam_pos.xyz);
        let org = wp + gns * max(0.010, dist * 0.0018);
        let sun_bounce = F.sun_col.rgb * (F.sun_dir.w * 0.35);
        let mat_len = arrayLength(&RT_MATS);
        let n_rays = select(4u, 1u, rough < 0.25);
        let spread = rough * rough * 0.35;
        var acc = vec3<f32>(0.0);
        for (var k = 0u; k < 4u; k = k + 1u) {
            if (k >= n_rays) { break; }
            var rd = select(rt_cone_dir(r0, clip.xy, k, 4.0, spread), r0, n_rays == 1u);
            let dg = dot(rd, gns);
            if (dg < 0.06) {
                rd = normalize(rd + gns * (0.08 - dg));
            }
            var rq: ray_query;
            rayQueryInitialize(&rq, RT_TLAS, RayDesc(0x01u, 0xFFu, 0.018, 28.0, org, rd));
            rayQueryProceed(&rq);
            let hit = rayQueryGetCommittedIntersection(&rq);
            if (hit.kind != 0u) {
                let idx = hit.instance_custom_data + hit.geometry_index;
                let m = select(vec4<f32>(albedo, 0.0), RT_MATS[idx], idx < mat_len);
                let bounce = m.rgb * (amb_d * 0.85 + sun_bounce) + m.rgb * m.w;
                let near_k = (1.0 - smoothstep(6.0, 26.0, hit.t) * 0.25) * mix(1.0, 0.88, clamp(rough, 0.0, 1.0));
                acc = acc + mix(env, bounce, near_k);
            } else {
                acc = acc + env;
            }
        }
        return acc / f32(n_rays);
    }
    let occ_w = smoothstep(0.25, 0.55, rough);
    if (occ_w > 0.0) {
        return mix(env, albedo * amb_d, reflection_blocked(clip, wp + n * 0.002, r) * occ_w);
    }
    return env;
}";
    s = s.replacen(anchor_mv_env, rt_mv_env, 1);

    Some(format!("enable wgpu_ray_query;\n{s}"))
}

#[derive(Clone)]
struct PendingGeo {
    size: wgpu::BlasTriangleGeometrySizeDescriptor,
    vb: wgpu::Buffer,
    first_vertex: u32,
    vertex_stride: u64,
    ib: wgpu::Buffer,
    first_index: u32,
}

struct SkinnedState {
    skin_bg: wgpu::BindGroup,
    vert_count: u32,
    geos: Vec<PendingGeo>,
    last_joints_ver: u64,
}

struct CachedBlas {
    /// `None` caches that this model/group has zero opaque shadow-caster geometry.
    blas: Option<wgpu::Blas>,
    vis_hash: u64,
    /// Tracks `gm.joints_ver` on rigid meshes too so live `update_verts` morphs
    /// or cloth deformations invalidate and rebuild their BLAS cleanly.
    last_verts_ver: u64,
    /// Material index per triangle geometry in `blas` (1:1 with `geometry_index`
    /// in WGSL `RayIntersection`, used to populate `RT_MATS`).
    geo_mats: Vec<usize>,
    skinned: Option<SkinnedState>,
    last_seen: u64,
}

/// Manages per-model (rigid & GPU-skinned) and per-cell BLASes plus the
/// scene-wide TLAS and per-geometry reflection material table (`RT_MATS`).
pub struct RtScene {
    pub bgl: wgpu::BindGroupLayout,
    pub bg: wgpu::BindGroup,
    tlas: wgpu::Tlas,
    mat_buf: wgpu::Buffer,
    mat_cap: usize,
    last_mats_hash: u64,
    skin_bgl: wgpu::BindGroupLayout,
    skin_pipe: wgpu::ComputePipeline,
    model_blases: HashMap<u64, CachedBlas>,
    cell_blases: HashMap<(u64, u16), CachedBlas>,
    frame: u64,
    prev_instances: usize,
    last_scene_hash: u64,
    pub stats_blases: usize,
    pub stats_instances: usize,
    pub stats_rebuilds: u64,
}

fn model_vis_hash(gm: &GpuModel) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    gm.meshes.len().hash(&mut h);
    for me in &gm.meshes {
        (me.visible, me.n_idx).hash(&mut h);
    }
    h.finish()
}

fn make_rt_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    tlas: &wgpu::Tlas,
    mat_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("rt shadow tlas bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: tlas.as_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: mat_buf.as_entire_binding(),
            },
        ],
    })
}

impl RtScene {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rt shadow tlas"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::AccelerationStructure {
                        vertex_return: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let tlas = device.create_tlas(&wgpu::CreateTlasDescriptor {
            label: Some("rt scene tlas"),
            max_instances: MAX_TLAS_INSTANCES,
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        });
        // Build the initial empty TLAS once so RT_TLAS is always valid from frame 0.
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("rt init tlas"),
        });
        enc.build_acceleration_structures(std::iter::empty(), std::iter::once(&tlas));
        queue.submit(Some(enc.finish()));
        let mat_cap = 256usize;
        let mut init_mats = vec![[0.18f32, 0.18, 0.18, 0.0]; mat_cap];
        init_mats[0] = [0.18, 0.18, 0.18, 0.0];
        let mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rt reflection mats"),
            contents: bytemuck::cast_slice(&init_mats),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });
        let bg = make_rt_bg(device, &bgl, &tlas, &mat_buf);

        let skin_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rt skinning"),
            source: wgpu::ShaderSource::Wgsl(SKIN_WGSL.into()),
        });
        let skin_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rt skinning"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let skin_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rt skinning"),
            bind_group_layouts: &[Some(&skin_bgl)],
            immediate_size: 0,
        });
        let skin_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("rt skinning"),
            layout: Some(&skin_layout),
            module: &skin_mod,
            entry_point: Some("cs_skin"),
            compilation_options: Default::default(),
            cache: None,
        });

        Self {
            bgl,
            bg,
            tlas,
            mat_buf,
            mat_cap,
            last_mats_hash: 0,
            skin_bgl,
            skin_pipe,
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

    /// Synchronize BLASes (both zero-copy rigid and live GPU-skinned), the
    /// scene TLAS, and (in Model Viewer, when `look.is_some()`) the per-geometry
    /// reflection bounce material table (`RT_MATS`). No-ops when unchanged.
    pub fn sync(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        models: &[&GpuModel],
        cells: &[(std::sync::Arc<CellGpu>, Vec<u16>)],
        eye: Vec3,
        look: Option<&Look>,
    ) {
        self.frame = self.frame.wrapping_add(1);
        let f = self.frame;

        let mut h = std::collections::hash_map::DefaultHasher::new();
        for &gm in models {
            if gm.n_normal() == 0 || gm.rt_transforms.is_empty() {
                continue;
            }
            gm.rt_id.hash(&mut h);
            gm.inst_ver.hash(&mut h);
            gm.rt_transforms.len().hash(&mut h);
            gm.joints_ver.load(Ordering::Relaxed).hash(&mut h);
            model_vis_hash(gm).hash(&mut h);
        }
        for (c, active) in cells {
            c.rt_id.hash(&mut h);
            for &g in active {
                g.hash(&mut h);
            }
        }
        let scene_hash = h.finish();

        // Hash material reflection colors for Model Viewer so live paint/plate/emissive
        // edits upload updated RT_MATS without rebuilding BLAS/TLAS geometry.
        let mats_hash = if let Some(lk) = look {
            let mut mh = std::collections::hash_map::DefaultHasher::new();
            scene_hash.hash(&mut mh);
            for c in lk.paint.iter().chain(&lk.paint2nd) {
                c.to_bits().hash(&mut mh);
            }
            lk.emissive.to_bits().hash(&mut mh);
            for &gm in models {
                gm.mat_rt_ver.load(Ordering::Relaxed).hash(&mut mh);
            }
            mh.finish() | 1
        } else {
            0
        };

        enum PendingKey {
            Model(u64, u64, u64, Vec<usize>),
            Cell(u64, u16),
        }
        let mut candidates: Vec<(f32, PendingKey, Vec<PendingGeo>)> = Vec::new();
        let mut skin_refits: Vec<u64> = Vec::new();
        let v_stride = std::mem::size_of::<crate::glb::Vertex>() as u64;
        let cv_stride = std::mem::size_of::<crate::cells::CellV>() as u64;

        for &gm in models {
            if gm.n_normal() == 0 || gm.rt_transforms.is_empty() || gm.rt_n_verts == 0 {
                continue;
            }
            let vh = model_vis_hash(gm);
            let jv = gm.joints_ver.load(Ordering::Relaxed);
            if let Some(entry) = self.model_blases.get_mut(&gm.rt_id) {
                if entry.vis_hash == vh {
                    if let Some(sk) = entry.skinned.as_mut() {
                        entry.last_seen = f;
                        if sk.last_joints_ver != jv {
                            sk.last_joints_ver = jv;
                            entry.last_verts_ver = jv;
                            skin_refits.push(gm.rt_id);
                        }
                        continue;
                    } else if entry.last_verts_ver == jv {
                        entry.last_seen = f;
                        continue;
                    }
                }
                // Part visibility toggled or rigid vertices updated via `update_verts`:
                // drop stale BLAS and rebuild cleanly.
                self.model_blases.remove(&gm.rt_id);
            }

            let is_skinned = gm.meshes.iter().any(|m| m.skinned);
            let first_v = gm.base_vertex.max(0) as u32;

            // Exclude alpha-tested cutouts (`mat_alpha == 1`, e.g. eyelashes, hair cards,
            // foliage leaves, fences) from opaque RT BLASes so they never cast solid
            // opaque box shadows; the hybrid `t_sun_map` pass casts true alpha-tested
            // shadows for cutouts and hair strands alongside pure opaque RT shadows.
            let is_rt_caster = |me: &crate::render3d::GpuMesh| -> bool {
                me.visible
                    && me.strand_lod.is_none()
                    && me.n_idx >= 3
                    && me.n_idx % 3 == 0
                    && gm.mat_decal[me.material].is_none()
                    && gm.mat_alpha[me.material] == 0
                    && !matches!(gm.mat_class[me.material], 5 | 6 | 8 | 12)
            };

            // Skinned non-pooled Model Viewer meshes: GPU-skin into a tightly-packed
            // 12 B/vert position buffer so posed characters & articulated vehicles
            // cast exact hardware RT shadows and reflections.
            if is_skinned {
                let Some(first_vb) = gm.meshes.first().map(|m| m.vb.clone()) else {
                    continue;
                };
                if gm.base_vertex != 0 || !first_vb.usage().contains(wgpu::BufferUsages::STORAGE) {
                    self.model_blases.insert(
                        gm.rt_id,
                        CachedBlas {
                            blas: None,
                            vis_hash: vh,
                            last_verts_ver: jv,
                            geo_mats: Vec::new(),
                            skinned: None,
                            last_seen: f,
                        },
                    );
                    continue;
                }
                let out_pos = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("rt skinned pos"),
                    size: (gm.rt_n_verts as u64) * 12,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::BLAS_INPUT,
                    mapped_at_creation: false,
                });
                let mut geos = Vec::new();
                let mut geo_mats = Vec::new();
                for me in &gm.meshes {
                    if !is_rt_caster(me) {
                        continue;
                    }
                    let first_i = (me.ib_range.start / 4) as u32;
                    let i_end = (first_i as u64 + me.n_idx as u64) * 4;
                    if i_end > me.ib.size() {
                        continue;
                    }
                    let (geo_vb, geo_first_v, geo_stride) = if me.skinned {
                        (out_pos.clone(), 0u32, 12u64)
                    } else {
                        (me.vb.clone(), first_v, v_stride)
                    };
                    geos.push(PendingGeo {
                        size: wgpu::BlasTriangleGeometrySizeDescriptor {
                            vertex_format: wgpu::VertexFormat::Float32x3,
                            vertex_count: gm.rt_n_verts,
                            index_format: Some(wgpu::IndexFormat::Uint32),
                            index_count: Some(me.n_idx),
                            flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
                        },
                        vb: geo_vb,
                        first_vertex: geo_first_v,
                        vertex_stride: geo_stride,
                        ib: me.ib.clone(),
                        first_index: first_i,
                    });
                    geo_mats.push(me.material);
                }
                if geos.is_empty() {
                    self.model_blases.insert(
                        gm.rt_id,
                        CachedBlas {
                            blas: None,
                            vis_hash: vh,
                            last_verts_ver: jv,
                            geo_mats: Vec::new(),
                            skinned: None,
                            last_seen: f,
                        },
                    );
                    continue;
                }
                let skin_ub = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("rt skinning uniform"),
                    contents: bytemuck::cast_slice(&[gm.rt_n_verts, first_v, 0u32, 0u32]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let skin_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("rt skinning bg"),
                    layout: &self.skin_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: first_vb.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: gm.joints_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: out_pos.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: skin_ub.as_entire_binding(),
                        },
                    ],
                });
                let size_descs: Vec<_> = geos.iter().map(|g| g.size.clone()).collect();
                let blas = device.create_blas(
                    &wgpu::CreateBlasDescriptor {
                        label: Some("skinned model rt blas"),
                        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD,
                        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                    },
                    wgpu::BlasGeometrySizeDescriptors::Triangles {
                        descriptors: size_descs,
                    },
                );
                self.model_blases.insert(
                    gm.rt_id,
                    CachedBlas {
                        blas: Some(blas),
                        vis_hash: vh,
                        last_verts_ver: jv,
                        geo_mats,
                        skinned: Some(SkinnedState {
                            skin_bg,
                            vert_count: gm.rt_n_verts,
                            geos,
                            last_joints_ver: jv,
                        }),
                        last_seen: f,
                    },
                );
                skin_refits.push(gm.rt_id);
                continue;
            }

            let mut geos = Vec::new();
            let mut geo_mats = Vec::new();
            for me in &gm.meshes {
                if !is_rt_caster(me) {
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
                geo_mats.push(me.material);
            }
            if geos.is_empty() {
                self.model_blases.insert(
                    gm.rt_id,
                    CachedBlas {
                        blas: None,
                        vis_hash: vh,
                        last_verts_ver: jv,
                        geo_mats: Vec::new(),
                        skinned: None,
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
            candidates.push((d2, PendingKey::Model(gm.rt_id, vh, jv, geo_mats), geos));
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
                            vis_hash: 0,
                            last_verts_ver: 0,
                            geo_mats: Vec::new(),
                            skinned: None,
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
                            vis_hash: 0,
                            last_verts_ver: 0,
                            geo_mats: Vec::new(),
                            skinned: None,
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
                    PendingKey::Model(..) => Some("model shadow blas"),
                    PendingKey::Cell(..) => Some("cell shadow blas"),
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

        let need_tlas =
            !pending.is_empty() || !skin_refits.is_empty() || scene_hash != self.last_scene_hash;
        let need_mats = look.is_some() && (need_tlas || mats_hash != self.last_mats_hash);
        if !need_tlas && !need_mats {
            self.maybe_prune(f);
            return;
        }

        // Insert newly created rigid BLASes into caches before packing RT_MATS / TLAS.
        for (key, blas, _) in &pending {
            match key {
                PendingKey::Model(id, vh, jv, geo_mats) => {
                    self.model_blases.insert(
                        *id,
                        CachedBlas {
                            blas: Some(blas.clone()),
                            vis_hash: *vh,
                            last_verts_ver: *jv,
                            geo_mats: geo_mats.clone(),
                            skinned: None,
                            last_seen: f,
                        },
                    );
                }
                PendingKey::Cell(id, g) => {
                    self.cell_blases.insert(
                        (*id, *g),
                        CachedBlas {
                            blas: Some(blas.clone()),
                            vis_hash: 0,
                            last_verts_ver: 0,
                            geo_mats: Vec::new(),
                            skinned: None,
                            last_seen: f,
                        },
                    );
                }
            }
        }

        // Pack per-geometry linear albedo + emissive colors for Model Viewer colored RT reflections.
        let mut model_mat_base: HashMap<u64, u32> = HashMap::new();
        if let Some(lk) = look {
            if need_mats {
                let mut rt_mats: Vec<[f32; 4]> = vec![[0.18, 0.18, 0.18, 0.0]];
                for &gm in models {
                    if gm.n_normal() == 0 || gm.rt_transforms.is_empty() {
                        continue;
                    }
                    let Some(entry) = self.model_blases.get(&gm.rt_id) else {
                        continue;
                    };
                    if entry.blas.is_none() || entry.geo_mats.is_empty() {
                        continue;
                    }
                    if let std::collections::hash_map::Entry::Vacant(v) =
                        model_mat_base.entry(gm.rt_id)
                    {
                        let base = rt_mats.len().min(0x00FF_FFFF) as u32;
                        v.insert(base);
                        for &m_idx in &entry.geo_mats {
                            rt_mats.push(gm.rt_material_color(m_idx, lk));
                        }
                    }
                }
                if rt_mats.len() > self.mat_cap {
                    let new_cap = rt_mats.len().next_power_of_two().max(256);
                    let mut padded = rt_mats;
                    padded.resize(new_cap, [0.18, 0.18, 0.18, 0.0]);
                    self.mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("rt reflection mats"),
                        contents: bytemuck::cast_slice(&padded),
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    });
                    self.mat_cap = new_cap;
                    self.bg = make_rt_bg(device, &self.bgl, &self.tlas, &self.mat_buf);
                } else {
                    queue.write_buffer(&self.mat_buf, 0, bytemuck::cast_slice(&rt_mats));
                }
                self.last_mats_hash = mats_hash;
            }
        }

        if !need_tlas {
            self.maybe_prune(f);
            return;
        }

        // Dispatch GPU compute skinning for any posed/animated models whose
        // joints changed since the last frame before building their BLASes.
        if !skin_refits.is_empty() {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("rt skinning"),
                timestamp_writes: None,
            });
            cp.set_pipeline(&self.skin_pipe);
            for &id in &skin_refits {
                if let Some(sk) = self.model_blases.get(&id).and_then(|e| e.skinned.as_ref()) {
                    cp.set_bind_group(0, &sk.skin_bg, &[]);
                    cp.dispatch_workgroups(sk.vert_count.div_ceil(64), 1, 1);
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
            let custom = model_mat_base.get(&gm.rt_id).copied().unwrap_or(0) & 0x00FF_FFFF;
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
                    insts.push((d2, wgpu::TlasInstance::new(blas, xform, 0, 0x02)));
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
        self.last_scene_hash = if deferred_remaining { 0 } else { scene_hash };
        self.stats_instances = n;
        self.stats_rebuilds += 1;
        self.stats_blases = self.model_blases.values().filter(|e| e.blas.is_some()).count()
            + self.cell_blases.values().filter(|e| e.blas.is_some()).count();

        // 3. Record BLAS (new rigid + updated skinned) + TLAS build on `enc`.
        let mut build_entries: Vec<wgpu::BlasBuildEntry<'_>> = Vec::with_capacity(
            pending.len() + skin_refits.len(),
        );
        for (_, blas, geos) in &pending {
            build_entries.push(wgpu::BlasBuildEntry {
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
            });
        }
        for &id in &skin_refits {
            if let Some(entry) = self.model_blases.get(&id) {
                if let (Some(blas), Some(sk)) = (&entry.blas, &entry.skinned) {
                    build_entries.push(wgpu::BlasBuildEntry {
                        blas,
                        geometry: wgpu::BlasGeometries::TriangleGeometries(
                            sk.geos
                                .iter()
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
                    });
                }
            }
        }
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
    fn vertex_layout_and_skin_wgsl_validate() {
        assert_eq!(std::mem::size_of::<crate::glb::Vertex>(), 88);
        assert_eq!(std::mem::offset_of!(crate::glb::Vertex, pos), 0);
        assert_eq!(std::mem::offset_of!(crate::glb::Vertex, joints), 60);
        assert_eq!(std::mem::offset_of!(crate::glb::Vertex, weights), 68);
        let module = naga::front::wgsl::parse_str(SKIN_WGSL).expect("parse SKIN_WGSL");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("validate SKIN_WGSL");
    }

    #[test]
    fn patched_shaders_validate_with_naga_ray_query() {
        let base = format!(
            "{}\n{}",
            include_str!("atmo_common.wgsl"),
            include_str!("shader.wgsl")
        );
        let rt_base = patch_shader(&base).expect("patch_shader on base shader.wgsl");
        assert!(rt_base.contains("var<storage, read> RT_MATS: array<vec4<f32>>;"));
        assert!(rt_base.contains("hit.instance_custom_data + hit.geometry_index"));
        assert!(rt_base.contains("fn model_hair_body_shadow("));
        assert!(rt_base.contains("fn rt_vogel_sun("));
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
