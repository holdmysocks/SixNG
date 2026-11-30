//! Cross-platform pure-WGSL 2× frame generation (motion-vector pass +
//! depth-aware bidirectional reprojection/interpolation).
//!
//! Works identically on Windows, Linux, and macOS (wgpu Vulkan / DX12 / Metal)
//! with zero C++ / CMake / SDK runtime dependencies:
//! - Pass 1 (`MOTION_WGSL`): resolves the 4× MSAA reversed-Z depth buffer into
//!   a 1× `R32Float` depth target and computes exact camera-reprojected
//!   screen-space UV motion vectors (`prev_uv - curr_uv`) into an `Rg16Float`
//!   velocity buffer.
//! - Pass 2 (`INTERP_WGSL`): synthesizes the midpoint frame (`t = 0.5`) between
//!   the previous and current real frames using 3×3 foreground-dilated motion
//!   vectors, reversed-Z relative depth disocclusion rejection, and a 3×3
//!   neighborhood color clamp to suppress ghosting on animated/skinned meshes.
//! - Cadence (`FrameGenState`): mirrors Metal 4's `FramePresentationMtl4`
//!   alternating schedule — on `Interpolated` slots we render real frame `N`,
//!   generate and present `N - 0.5`, and request one follow-up tick; on `Real`
//!   slots we skip the entire 3D scene pass and present cached real frame `N`.
//!   Still-camera accumulation and scene cuts bypass interpolation cleanly.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

/// User-selectable frame generation mode (opt-in, default `Off`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameGenMode {
    #[default]
    Off,
    /// Pure-WGSL 2× frame generation (motion vectors + depth-aware midpoint
    /// interpolation alternating with cached real frames).
    On,
}

impl FrameGenMode {
    pub fn enabled(self) -> bool {
        self == Self::On
    }

    /// Reads `SIXNG_ENABLE_FRAME_GENERATION` (matching the Metal 4 backend).
    pub fn from_env() -> Self {
        match std::env::var("SIXNG_ENABLE_FRAME_GENERATION") {
            Ok(v) if !v.trim().is_empty() && v.trim() != "0" && !v.eq_ignore_ascii_case("false") => {
                Self::On
            }
            _ => Self::Off,
        }
    }
}

/// Which slot of the 2× alternating presentation cadence runs next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameGenPhase {
    /// Render a new real frame `N`, synthesize and present `N - 0.5`.
    Interpolated,
    /// Skip the 3D scene pass and present the already-rendered real frame `N`.
    Real,
}

/// Live presentation counters exposed for diagnostics / hover tooltips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameGenStats {
    pub real_presents: u64,
    pub interpolated_presents: u64,
    pub fallback_presents: u64,
}

/// Decision made by [`FrameGenState`] before encoding a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameGenAction {
    /// Skip the 3D scene pass completely and present cached `history_color[slot]`.
    PresentCachedReal { slot: usize },
    /// Render real frame `N` into `curr_slot`, compute motion vs `prev_slot`,
    /// synthesize and present the midpoint frame `N - 0.5`, then schedule a
    /// follow-up tick to present `N`.
    RenderAndInterpolate { prev_slot: usize, curr_slot: usize },
    /// Render real frame `N` into `curr_slot`, record its depth/color history
    /// (so the next moving frame can interpolate), and present `N` directly
    /// (used on first frame, scene cuts, and still-camera accumulation).
    RenderDirect { curr_slot: usize, count_as_fallback: bool },
}

/// Motion uniform shared by the motion-vector pass and interpolation pass.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct MotionU {
    pub inv_curr_vp: [[f32; 4]; 4],
    pub prev_vp: [[f32; 4]; 4],
    /// `[1.0 / w, 1.0 / h, w as f32, h as f32]`
    pub size_inv: [f32; 4],
    /// `[t_interp, depth_rel_thresh, max_mv_len, cut_flag]`
    pub params: [f32; 4],
}

/// Maximum normalized screen-space motion length before smoothly falling back
/// to the real frame (prevents smearing on violent camera whips / teleports).
pub const MAX_MV_LEN: f32 = 0.28;
/// Relative reversed-Z depth error threshold (5%) for disocclusion rejection.
pub const DEPTH_REL_THRESH: f32 = 0.05;
/// Camera rotation dot-product cutoff below which a camera snap is treated as
/// a hard scene cut (`cos(30 deg) ≈ 0.866`).
const CUT_FWD_DOT: f32 = 0.866;

/// Pass 1: 4× MSAA reversed-Z depth resolve (`R32Float`) + camera reprojected
/// screen-space UV motion vector (`Rg16Float`: `prev_uv - curr_uv`).
pub const MOTION_WGSL: &str = r#"
struct MotionU {
    inv_curr_vp: mat4x4<f32>,
    prev_vp: mat4x4<f32>,
    size_inv: vec4<f32>,
    params: vec4<f32>,
};

@group(0) @binding(0) var depth_ms: texture_depth_multisampled_2d;
@group(0) @binding(1) var<uniform> u: MotionU;

struct MotionOut {
    @location(0) motion: vec2<f32>,
    @location(1) depth: f32,
};

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fs(@builtin(position) pos: vec4<f32>) -> MotionOut {
    let c = vec2<i32>(pos.xy);
    // Reversed-Z (near = 1.0, far = 0.0): pick the closest MSAA sample so
    // foreground silhouettes carry foreground motion instead of sky/background.
    let d0 = textureLoad(depth_ms, c, 0);
    let d1 = textureLoad(depth_ms, c, 1);
    let d2 = textureLoad(depth_ms, c, 2);
    let d3 = textureLoad(depth_ms, c, 3);
    let d = max(max(d0, d1), max(d2, d3));

    var mv = vec2<f32>(0.0, 0.0);
    if (u.params.w < 0.5) {
        let d_proj = select(d, 1.0e-4, d <= 1.0e-6);
        let uv = pos.xy * u.size_inv.xy;
        let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
        let world_h = u.inv_curr_vp * vec4<f32>(ndc, d_proj, 1.0);
        if (abs(world_h.w) > 1.0e-7) {
            let world = world_h.xyz / world_h.w;
            let prev_h = u.prev_vp * vec4<f32>(world, 1.0);
            if (prev_h.w > 1.0e-5) {
                let prev_ndc = prev_h.xy / prev_h.w;
                let prev_uv = vec2<f32>(prev_ndc.x * 0.5 + 0.5, 0.5 - prev_ndc.y * 0.5);
                mv = clamp(prev_uv - uv, vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0));
            }
        }
    }
    return MotionOut(mv, d);
}
"#;

/// Pass 2: Depth-aware bidirectional motion-compensated midpoint interpolation.
pub const INTERP_WGSL: &str = r#"
struct MotionU {
    inv_curr_vp: mat4x4<f32>,
    prev_vp: mat4x4<f32>,
    size_inv: vec4<f32>,
    params: vec4<f32>,
};

@group(0) @binding(0) var prev_color: texture_2d<f32>;
@group(0) @binding(1) var curr_color: texture_2d<f32>;
@group(0) @binding(2) var prev_depth: texture_2d<f32>;
@group(0) @binding(3) var curr_depth: texture_2d<f32>;
@group(0) @binding(4) var motion_tex: texture_2d<f32>;
@group(0) @binding(5) var lin_samp: sampler;
@group(0) @binding(6) var<uniform> u: MotionU;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

fn clamp_coord(c: vec2<i32>, dims: vec2<i32>) -> vec2<i32> {
    return clamp(c, vec2<i32>(0, 0), dims - vec2<i32>(1, 1));
}

fn uv_to_coord(uv: vec2<f32>, dims: vec2<i32>) -> vec2<i32> {
    return clamp_coord(vec2<i32>(uv * vec2<f32>(dims)), dims);
}

// 3x3 foreground-dilated motion vector lookup in reversed-Z (largest depth wins).
fn dilated_motion(center: vec2<i32>, dims: vec2<i32>) -> vec2<f32> {
    var best_d = -1.0;
    var best_c = center;
    for (var dy: i32 = -1; dy <= 1; dy = dy + 1) {
        for (var dx: i32 = -1; dx <= 1; dx = dx + 1) {
            let c = clamp_coord(center + vec2<i32>(dx, dy), dims);
            let d = textureLoad(curr_depth, c, 0).r;
            if (d > best_d) {
                best_d = d;
                best_c = c;
            }
        }
    }
    return textureLoad(motion_tex, best_c, 0).xy;
}

fn in_bounds(uv: vec2<f32>) -> bool {
    return uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0;
}

@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(u.size_inv.zw);
    let uv = pos.xy * u.size_inv.xy;
    let base_c = clamp_coord(vec2<i32>(pos.xy), dims);
    let t = u.params.x;
    let depth_thresh = u.params.y;
    let max_mv = u.params.z;

    if (u.params.w > 0.5) {
        return textureSampleLevel(curr_color, lin_samp, uv, 0.0);
    }

    // One-step fixed-point refinement maps the midpoint pixel back into frame N's
    // coordinate space so foreground silhouettes track their own velocity cleanly.
    let mv0 = dilated_motion(base_c, dims);
    let est_curr_uv = clamp(uv - t * mv0, vec2<f32>(0.0), vec2<f32>(1.0));
    let mv = dilated_motion(uv_to_coord(est_curr_uv, dims), dims);

    let mv_len = length(mv);
    if (mv_len < 1.0e-5) {
        let c_curr = textureSampleLevel(curr_color, lin_samp, uv, 0.0);
        return c_curr;
    }

    let uv_curr = uv - t * mv;
    let uv_prev = uv + (1.0 - t) * mv;
    let ok_curr = in_bounds(uv_curr);
    let ok_prev = in_bounds(uv_prev);

    let safe_curr_uv = clamp(uv_curr, vec2<f32>(0.0), vec2<f32>(1.0));
    let safe_prev_uv = clamp(uv_prev, vec2<f32>(0.0), vec2<f32>(1.0));
    let c_curr = textureSampleLevel(curr_color, lin_samp, safe_curr_uv, 0.0);
    let c_prev = textureSampleLevel(prev_color, lin_samp, safe_prev_uv, 0.0);

    // Relative reversed-Z depth consistency: reproject (uv_curr, d_curr) into
    // prev_vp and compare against sampled prev_depth at uv_prev.
    let c_curr_i = uv_to_coord(safe_curr_uv, dims);
    let c_prev_i = uv_to_coord(safe_prev_uv, dims);
    let d_curr = textureLoad(curr_depth, c_curr_i, 0).r;
    let d_prev = textureLoad(prev_depth, c_prev_i, 0).r;

    var depth_disoccluded = false;
    if (d_curr > 1.0e-6 && d_prev > 1.0e-6) {
        let ndc = vec2<f32>(safe_curr_uv.x * 2.0 - 1.0, 1.0 - safe_curr_uv.y * 2.0);
        let world_h = u.inv_curr_vp * vec4<f32>(ndc, d_curr, 1.0);
        if (abs(world_h.w) > 1.0e-7) {
            let prev_h = u.prev_vp * vec4<f32>(world_h.xyz / world_h.w, 1.0);
            if (prev_h.w > 1.0e-5) {
                let expected_d_prev = prev_h.z / prev_h.w;
                let denom = max(max(d_prev, expected_d_prev), 1.0e-4);
                let rel_err = abs(d_prev - expected_d_prev) / denom;
                depth_disoccluded = rel_err > depth_thresh;
            } else {
                depth_disoccluded = true;
            }
        }
    } else if ((d_curr > 1.0e-6) != (d_prev > 1.0e-6)) {
        // Sky vs geometry boundary mismatch.
        depth_disoccluded = true;
    }

    // 3x3 neighborhood color box around uv_curr suppresses ghosting when a
    // skinned limb or spinning rotor moves independently of camera motion.
    var nb_min = c_curr.rgb;
    var nb_max = c_curr.rgb;
    for (var dy: i32 = -1; dy <= 1; dy = dy + 1) {
        for (var dx: i32 = -1; dx <= 1; dx = dx + 1) {
            let s = textureLoad(curr_color, clamp_coord(c_curr_i + vec2<i32>(dx, dy), dims), 0).rgb;
            nb_min = min(nb_min, s);
            nb_max = max(nb_max, s);
        }
    }
    let margin = vec3<f32>(0.04, 0.04, 0.04);
    let c_prev_clamped = clamp(c_prev.rgb, nb_min - margin, nb_max + margin);
    let ghost_dist = length(c_prev.rgb - c_prev_clamped);
    let ghost_k = smoothstep(0.08, 0.32, ghost_dist);

    var w = t;
    if (!ok_prev && ok_curr) {
        w = 1.0;
    } else if (!ok_curr && ok_prev) {
        w = 0.0;
    } else if (depth_disoccluded) {
        w = 1.0;
    } else {
        w = mix(t, 1.0, ghost_k * 0.75);
    }

    var blended = vec4<f32>(mix(c_prev_clamped, c_curr.rgb, w), mix(c_prev.a, c_curr.a, w));

    // Smoothly fall back to the unwarped real frame on extreme per-frame motion.
    let extreme_k = smoothstep(max_mv * 0.7, max_mv, mv_len);
    if (extreme_k > 0.0) {
        let raw_curr = textureSampleLevel(curr_color, lin_samp, uv, 0.0);
        blended = mix(blended, raw_curr, extreme_k);
    }
    return blended;
}
"#;

const MOTION_FMT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;
const DEPTH_COPY_FMT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

/// Per-viewport textures and prebuilt bind groups for [`FrameGen`].
pub struct Targets {
    pub out: wgpu::Texture,
    pub out_view: wgpu::TextureView,
    history_color: [wgpu::Texture; 2],
    history_depth_view: [wgpu::TextureView; 2],
    motion_view: wgpu::TextureView,
    motion_bg: wgpu::BindGroup,
    /// `interp_bg[curr_slot]` samples `prev = 1 - curr_slot` and `curr = curr_slot`.
    interp_bg: [wgpu::BindGroup; 2],
    size: [u32; 2],
}

/// GPU pipelines for pure-WGSL 2× frame generation.
pub struct FrameGen {
    motion_bgl: wgpu::BindGroupLayout,
    motion_pipe: wgpu::RenderPipeline,
    interp_bgl: wgpu::BindGroupLayout,
    interp_pipe: wgpu::RenderPipeline,
    motion_ub: wgpu::Buffer,
    sampler: wgpu::Sampler,
    pub out_fmt: wgpu::TextureFormat,
}

impl FrameGen {
    pub fn new(device: &wgpu::Device, out_fmt: wgpu::TextureFormat) -> Self {
        let motion_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("framegen motion"),
            source: wgpu::ShaderSource::Wgsl(MOTION_WGSL.into()),
        });
        let interp_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("framegen interp"),
            source: wgpu::ShaderSource::Wgsl(INTERP_WGSL.into()),
        });

        let ub_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let tex2d = |binding: u32, filterable: bool| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };

        let motion_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("framegen motion"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: true,
                    },
                    count: None,
                },
                ub_entry(1),
            ],
        });
        let motion_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("framegen motion"),
            bind_group_layouts: &[Some(&motion_bgl)],
            immediate_size: 0,
        });
        let motion_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("framegen motion"),
            layout: Some(&motion_layout),
            vertex: wgpu::VertexState {
                module: &motion_mod,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &motion_mod,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: MOTION_FMT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    Some(wgpu::ColorTargetState {
                        format: DEPTH_COPY_FMT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
            }),
            multiview_mask: None,
            cache: None,
        });

        let interp_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("framegen interp"),
            entries: &[
                tex2d(0, true),  // prev_color
                tex2d(1, true),  // curr_color
                tex2d(2, false), // prev_depth (R32Float, point-loaded)
                tex2d(3, false), // curr_depth (R32Float, point-loaded)
                tex2d(4, false), // motion_tex (Rg16Float, point-loaded)
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                ub_entry(6),
            ],
        });
        let interp_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("framegen interp"),
            bind_group_layouts: &[Some(&interp_bgl)],
            immediate_size: 0,
        });
        let interp_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("framegen interp"),
            layout: Some(&interp_layout),
            vertex: wgpu::VertexState {
                module: &interp_mod,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &interp_mod,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: out_fmt,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let motion_ub = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("framegen uniform"),
            size: std::mem::size_of::<MotionU>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("framegen linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Self {
            motion_bgl,
            motion_pipe,
            interp_bgl,
            interp_pipe,
            motion_ub,
            sampler,
            out_fmt,
        }
    }

    /// Allocate the viewport-sized ping-pong color/depth history, `Rg16Float`
    /// motion vector buffer, and final output texture.
    pub fn targets(
        &self,
        device: &wgpu::Device,
        depth_read: &wgpu::TextureView,
        size: [u32; 2],
        views: bool,
    ) -> Targets {
        let mk = |label: &str,
                  fmt: wgpu::TextureFormat,
                  usage: wgpu::TextureUsages,
                  view_formats: &'static [wgpu::TextureFormat]| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: fmt,
                usage,
                view_formats,
            })
        };
        let rt_tex = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let hist_usage = wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC;

        let history_color = [
            mk("framegen hist color 0", self.out_fmt, hist_usage, &[]),
            mk("framegen hist color 1", self.out_fmt, hist_usage, &[]),
        ];
        let history_color_view = [
            history_color[0].create_view(&Default::default()),
            history_color[1].create_view(&Default::default()),
        ];
        let history_depth_view = [
            mk("framegen hist depth 0", DEPTH_COPY_FMT, rt_tex, &[]).create_view(&Default::default()),
            mk("framegen hist depth 1", DEPTH_COPY_FMT, rt_tex, &[]).create_view(&Default::default()),
        ];
        let motion_view =
            mk("framegen motion rg16f", MOTION_FMT, rt_tex, &[]).create_view(&Default::default());
        let out = mk(
            "framegen out",
            self.out_fmt,
            rt_tex | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            crate::render3d::shown_view_formats(self.out_fmt, views),
        );
        let out_view = out.create_view(&Default::default());

        let motion_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("framegen motion"),
            layout: &self.motion_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(depth_read),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.motion_ub.as_entire_binding(),
                },
            ],
        });

        let mk_interp_bg = |curr_slot: usize| {
            let prev_slot = 1 - curr_slot;
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("framegen interp"),
                layout: &self.interp_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&history_color_view[prev_slot]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&history_color_view[curr_slot]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&history_depth_view[prev_slot]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&history_depth_view[curr_slot]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&motion_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: self.motion_ub.as_entire_binding(),
                    },
                ],
            })
        };
        let interp_bg = [mk_interp_bg(0), mk_interp_bg(1)];

        Targets {
            out,
            out_view,
            history_color,
            history_depth_view,
            motion_view,
            motion_bg,
            interp_bg,
            size,
        }
    }

    fn copy_full(enc: &mut wgpu::CommandEncoder, src: &wgpu::Texture, dst: &wgpu::Texture, size: [u32; 2]) {
        enc.copy_texture_to_texture(
            src.as_image_copy(),
            dst.as_image_copy(),
            wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
        );
    }

    /// Record Pass 1 (`Rg16Float` motion vectors + `R32Float` depth resolve)
    /// and stash `src_frame` into `history_color[curr_slot]`.
    pub fn record_history(
        &self,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        t: &Targets,
        src_frame: &wgpu::Texture,
        curr_slot: usize,
        curr_vp: Mat4,
        prev_vp: Mat4,
        is_cut: bool,
    ) {
        let u = MotionU {
            inv_curr_vp: curr_vp.inverse().to_cols_array_2d(),
            prev_vp: prev_vp.to_cols_array_2d(),
            size_inv: [
                1.0 / t.size[0].max(1) as f32,
                1.0 / t.size[1].max(1) as f32,
                t.size[0] as f32,
                t.size[1] as f32,
            ],
            params: [0.5, DEPTH_REL_THRESH, MAX_MV_LEN, if is_cut { 1.0 } else { 0.0 }],
        };
        queue.write_buffer(&self.motion_ub, 0, bytemuck::bytes_of(&u));

        Self::copy_full(enc, src_frame, &t.history_color[curr_slot], t.size);

        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("framegen motion"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: &t.motion_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() }),
                        store: wgpu::StoreOp::Store,
                    },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: &t.history_depth_view[curr_slot],
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() }),
                        store: wgpu::StoreOp::Store,
                    },
                }),
            ],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_pipeline(&self.motion_pipe);
        rp.set_bind_group(0, &t.motion_bg, &[]);
        rp.draw(0..3, 0..1);
    }

    /// Run Pass 2 (depth-aware midpoint interpolation) into `t.out`.
    pub fn run_interpolate(&self, enc: &mut wgpu::CommandEncoder, t: &Targets, curr_slot: usize) {
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("framegen interp"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &t.out_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_pipeline(&self.interp_pipe);
        rp.set_bind_group(0, &t.interp_bg[curr_slot], &[]);
        rp.draw(0..3, 0..1);
    }

    /// Present the real frame directly into `t.out` (either cached or freshly
    /// rendered).
    pub fn present_real(enc: &mut wgpu::CommandEncoder, t: &Targets, slot: usize) {
        Self::copy_full(enc, &t.history_color[slot], &t.out, t.size);
    }
}

/// CPU-side temporal cadence & cut-detection state machine for 2× frame gen.
#[derive(Clone, Debug)]
pub struct FrameGenState {
    curr_slot: usize,
    has_history: bool,
    phase: FrameGenPhase,
    prev_vp: Mat4,
    prev_eye: Vec3,
    prev_fwd: Vec3,
    prev_scene_sig: u64,
    pub stats: FrameGenStats,
}

impl Default for FrameGenState {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameGenState {
    pub fn new() -> Self {
        Self {
            curr_slot: 0,
            has_history: false,
            phase: FrameGenPhase::Interpolated,
            prev_vp: Mat4::IDENTITY,
            prev_eye: Vec3::ZERO,
            prev_fwd: Vec3::NEG_Z,
            prev_scene_sig: 0,
            stats: FrameGenStats::default(),
        }
    }

    /// Reset history (called on target resize, mode toggle, or model swap).
    pub fn reset(&mut self) {
        self.has_history = false;
        self.phase = FrameGenPhase::Interpolated;
    }

    /// True right after presenting an interpolated midpoint frame (`N - 0.5`):
    /// the caller should request one more repaint so the crisp real frame `N`
    /// is shown on the very next vsync even if input stopped.
    pub fn needs_real_followup(&self) -> bool {
        self.has_history && self.phase == FrameGenPhase::Real
    }

    /// The `view_proj` of the previous real frame (`prev_slot`).
    pub fn prev_vp(&self) -> Mat4 {
        self.prev_vp
    }

    /// Decide what to encode for this tick given the current camera, scene
    /// signature (models/visibility/mode), and whether the view is static.
    pub fn begin_frame(
        &mut self,
        curr_vp: Mat4,
        eye: Vec3,
        fwd: Vec3,
        scene_sig: u64,
        view_static: bool,
    ) -> FrameGenAction {
        let fwd_n = fwd.normalize_or_zero();
        let cam_changed = self.has_history
            && ((eye - self.prev_eye).length_squared() > 1e-8
                || fwd_n.dot(self.prev_fwd) < 1.0 - 1e-7
                || !mats_close(curr_vp, self.prev_vp));
        let hard_cut = !self.has_history
            || scene_sig != self.prev_scene_sig
            || fwd_n.dot(self.prev_fwd) < CUT_FWD_DOT
            || !curr_vp.is_finite();

        // If we presented an interpolated frame (N - 0.5) on the previous tick
        // and no hard scene cut happened, skip the 3D scene pass and present
        // the already-rendered real frame N now!
        if self.phase == FrameGenPhase::Real && self.has_history && scene_sig == self.prev_scene_sig {
            self.phase = FrameGenPhase::Interpolated;
            self.stats.real_presents += 1;
            return FrameGenAction::PresentCachedReal {
                slot: self.curr_slot,
            };
        }

        // First frame, hard cut (model switch / camera snap), or stationary
        // camera (still-camera accumulation or static view watching a skinned
        // animation): render and present directly, refreshing history so the
        // next moving camera frame pairs cleanly.
        if hard_cut || !cam_changed || view_static {
            let slot = self.curr_slot;
            self.phase = FrameGenPhase::Interpolated;
            let count_as_fallback = hard_cut && self.has_history;
            if count_as_fallback {
                self.stats.fallback_presents += 1;
            } else {
                self.stats.real_presents += 1;
            }
            return FrameGenAction::RenderDirect {
                curr_slot: slot,
                count_as_fallback,
            };
        }

        // Active motion with valid previous frame: render real frame N into the
        // opposite ring slot, synthesize midpoint N - 0.5, and queue N for the
        // next tick.
        let prev_slot = self.curr_slot;
        let curr_slot = 1 - prev_slot;
        self.phase = FrameGenPhase::Real;
        self.stats.interpolated_presents += 1;
        FrameGenAction::RenderAndInterpolate {
            prev_slot,
            curr_slot,
        }
    }

    /// Commit history metadata after a real frame has been encoded into `slot`.
    pub fn commit_real(&mut self, slot: usize, vp: Mat4, eye: Vec3, fwd: Vec3, scene_sig: u64) {
        self.curr_slot = slot;
        self.has_history = true;
        self.prev_vp = vp;
        self.prev_eye = eye;
        self.prev_fwd = fwd.normalize_or_zero();
        self.prev_scene_sig = scene_sig;
    }
}

fn mats_close(a: Mat4, b: Mat4) -> bool {
    let aa = a.to_cols_array();
    let bb = b.to_cols_array();
    aa.iter().zip(bb.iter()).all(|(x, y)| (x - y).abs() <= 1e-6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec4;

    #[test]
    fn shaders_validate_with_naga() {
        for (name, src) in [("motion", MOTION_WGSL), ("interp", INTERP_WGSL)] {
            let module = naga::front::wgsl::parse_str(src)
                .unwrap_or_else(|e| panic!("{name} WGSL parse failed:\n{}", e.emit_to_string(src)));
            let mut validator = naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::empty(),
            );
            validator
                .validate(&module)
                .unwrap_or_else(|e| panic!("{name} WGSL validation failed: {e:?}"));
        }
    }

    #[test]
    fn motion_reprojection_math_matches_reversed_z_midpoint() {
        let proj = Mat4::perspective_rh(45f32.to_radians(), 16.0 / 9.0, 200.0, 0.1);
        let prev_vp = proj * Mat4::look_at_rh(Vec3::new(0.0, 1.0, 5.0), Vec3::new(0.0, 1.0, 0.0), Vec3::Y);
        let curr_vp = proj * Mat4::look_at_rh(Vec3::new(0.4, 1.0, 5.0), Vec3::new(0.4, 1.0, 0.0), Vec3::Y);

        // Static world point directly ahead of the current camera.
        let world = Vec3::new(0.4, 1.0, 0.0);
        let c_clip = curr_vp * world.extend(1.0);
        let c_ndc = c_clip.truncate() / c_clip.w;
        let curr_uv = [c_ndc.x * 0.5 + 0.5, 0.5 - c_ndc.y * 0.5];
        let depth = c_ndc.z;
        assert!((curr_uv[0] - 0.5).abs() < 1e-5 && (curr_uv[1] - 0.5).abs() < 1e-5);
        assert!(depth > 0.0 && depth < 1.0);

        // Mirror MOTION_WGSL: unproject (curr_uv, depth) -> prev_vp -> mv = prev_uv - curr_uv.
        let ndc = [curr_uv[0] * 2.0 - 1.0, 1.0 - curr_uv[1] * 2.0];
        let w_h = curr_vp.inverse() * Vec4::new(ndc[0], ndc[1], depth, 1.0);
        let w_rec = w_h.truncate() / w_h.w;
        assert!((w_rec - world).length() < 1e-3);

        let p_clip = prev_vp * w_rec.extend(1.0);
        let p_ndc = p_clip.truncate() / p_clip.w;
        let prev_uv = [p_ndc.x * 0.5 + 0.5, 0.5 - p_ndc.y * 0.5];
        let mv = [prev_uv[0] - curr_uv[0], prev_uv[1] - curr_uv[1]];
        // Camera panned +X, so the static world point was further to the right
        // in the previous frame (`prev_uv.x > curr_uv.x` => `mv.x > 0`).
        assert!(mv[0] > 0.01, "expected positive horizontal motion, got {mv:?}");
        assert!(mv[1].abs() < 1e-5);

        // Mirror INTERP_WGSL at midpoint p = 0.5 * (prev_uv + curr_uv), t = 0.5:
        let mid_uv = [0.5 * (prev_uv[0] + curr_uv[0]), 0.5 * (prev_uv[1] + curr_uv[1])];
        let sample_curr = [mid_uv[0] - 0.5 * mv[0], mid_uv[1] - 0.5 * mv[1]];
        let sample_prev = [mid_uv[0] + 0.5 * mv[0], mid_uv[1] + 0.5 * mv[1]];
        assert!((sample_curr[0] - curr_uv[0]).abs() < 1e-5);
        assert!((sample_prev[0] - prev_uv[0]).abs() < 1e-5);
    }

    #[test]
    fn pacer_alternates_interpolated_and_real_and_handles_cuts_and_still() {
        let proj = Mat4::perspective_rh(45f32.to_radians(), 1.5, 200.0, 0.1);
        let vp_at = |x: f32| {
            let eye = Vec3::new(x, 1.0, 5.0);
            let fwd = Vec3::NEG_Z;
            (proj * Mat4::look_at_rh(eye, eye + fwd, Vec3::Y), eye, fwd)
        };

        let mut st = FrameGenState::new();
        // Frame 0: cold history -> renders directly into slot 0.
        let (vp0, e0, f0) = vp_at(0.0);
        assert_eq!(
            st.begin_frame(vp0, e0, f0, 42, false),
            FrameGenAction::RenderDirect {
                curr_slot: 0,
                count_as_fallback: false
            }
        );
        st.commit_real(0, vp0, e0, f0, 42);
        assert!(!st.needs_real_followup());

        // Frame 1: camera moves -> renders real frame into slot 1 & presents midpoint 0.5.
        let (vp1, e1, f1) = vp_at(0.1);
        assert_eq!(
            st.begin_frame(vp1, e1, f1, 42, false),
            FrameGenAction::RenderAndInterpolate {
                prev_slot: 0,
                curr_slot: 1
            }
        );
        st.commit_real(1, vp1, e1, f1, 42);
        assert!(st.needs_real_followup());

        // Frame 2: real follow-up skips 3D scene pass and presents cached slot 1!
        assert_eq!(
            st.begin_frame(vp1, e1, f1, 42, false),
            FrameGenAction::PresentCachedReal { slot: 1 }
        );
        assert!(!st.needs_real_followup());

        // Frame 3: camera stops (static) -> direct render, no interpolation jitter.
        assert_eq!(
            st.begin_frame(vp1, e1, f1, 42, true),
            FrameGenAction::RenderDirect {
                curr_slot: 1,
                count_as_fallback: false
            }
        );
        st.commit_real(1, vp1, e1, f1, 42);

        // Frame 4: model switch (scene_sig changes) -> hard cut fallback, no ghosting.
        let (vp2, e2, f2) = vp_at(0.2);
        assert_eq!(
            st.begin_frame(vp2, e2, f2, 99, false),
            FrameGenAction::RenderDirect {
                curr_slot: 1,
                count_as_fallback: true
            }
        );
        assert_eq!(
            st.stats,
            FrameGenStats {
                real_presents: 3,
                interpolated_presents: 1,
                fallback_presents: 1,
            }
        );
    }
}
