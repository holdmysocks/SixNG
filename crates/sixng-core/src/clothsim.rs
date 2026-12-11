//! Real-time CPU XPBD/Verlet garment cloth physics, render-mesh cage binder,
//! and generic opt-in `SEC_*` secondary-bone angular spring solver.
//!
//! Designed to run alongside [`crate::hairsim`] in the same RAGE Z-up metre
//! simulation frame (reusing [`crate::groom::Colliders`] and
//! [`crate::hairsim::LiveBoundRig`]), with ergonomic glTF Y-up wrappers so
//! preview renderers and exporters can deform skinned garment meshes and
//! secondary bones directly.

use crate::cloth::{self, ParticleSkin, Set};
use crate::groom::Colliders;
use crate::hairsim::{rage_to_yup, LiveBoundRig};
use anyhow::Result;
use glam::{Mat3, Mat4, Quat, Vec3, Vec4};
use std::collections::{BTreeSet, HashMap};

/// Hard upper bound on `SEC_*` secondary bone angular deflection (degrees).
pub const MAX_SECONDARY_ANGLE_DEG: f32 = 25.0;

/// Convert a point or vector from glTF Y-up `(x, y, z)` to RAGE Z-up `(x, -z, y)`.
#[inline]
pub fn yup_to_rage(p: [f32; 3]) -> [f32; 3] {
    [p[0], -p[2], p[1]]
}

/// True when a joint name follows the engine's generic secondary-bone prefix.
#[inline]
pub fn is_secondary_bone(name: &str) -> bool {
    name.starts_with("SEC_")
}

// ---------------------------------------------------------------------------
// Outfit cloth + collider loader helpers
// ---------------------------------------------------------------------------

/// One decoded garment `phVerletCloth` LOD 0 set paired with its garment name.
pub struct OutfitClothSet {
    pub garment: String,
    pub source_id: String,
    pub set: Set,
}

/// Load LOD 0 `phVerletCloth` sets for all worn garments in `part_names` that
/// carry cloth data in `packs.rpf`.
pub fn load_outfit_cloth_sets(
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    work: &std::path::Path,
    part_names: &[String],
) -> Result<Vec<OutfitClothSet>> {
    let links = cloth::load_or_build_cloth_links(a, all, work)?;
    let by_off: HashMap<u64, &crate::scan::Entry> = all.iter().map(|e| (e.off, e)).collect();
    let empty_names = HashMap::new();
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    let mut out = Vec::new();
    for pname in part_names {
        let key = pname.to_ascii_lowercase();
        let Some(entry) = links.by_garment.get(&key) else { continue };
        for &off in &entry.cloth_offs {
            if !seen.insert(off) {
                continue;
            }
            let Some(e) = by_off.get(&off) else { continue };
            let Ok(r) = crate::resource::Resource::load_sys(&a.path, e) else { continue };
            let Ok(mut parsed) = cloth::parse(&r, &empty_names) else { continue };
            if parsed.sets.is_empty() {
                continue;
            }
            let set = parsed.sets.remove(0);
            if set.particles.is_empty() {
                continue;
            }
            out.push(OutfitClothSet {
                garment: pname.clone(),
                source_id: e.id.clone(),
                set,
            });
        }
    }
    Ok(out)
}

/// Build a live bone-attached capsule & box collider rig for an outfit's body
/// rig (`defaultfemale_fr1_000_bounds` / `defaultmale_mr1_000_bounds`) plus
/// every worn garment's `char_bipedbounds_<sex>_<garment>` fragment.
///
/// `glb_joints` supplies `(joint_name, inv_bind_yup_cols)` matching the viewer
/// skeleton so [`LiveBoundRig::evaluate`] can run every frame against
/// `hairsim::yup_skins_to_rage(&skin_yup)`.
pub fn outfit_collider_rig(
    a: &crate::game::ArchiveInfo,
    all: &[crate::scan::Entry],
    part_names: &[String],
    glb_joints: &[(String, [f32; 16])],
) -> LiveBoundRig {
    let lower: Vec<String> = part_names.iter().map(|s| s.to_ascii_lowercase()).collect();
    let has = |k: &str| lower.iter().any(|n| n.contains(k));
    let mut sources: Vec<String> = Vec::new();
    let sex = if has("_fr1_") {
        sources.push("defaultfemale_fr1_000_bounds".into());
        Some("female")
    } else if has("_mr1_") {
        sources.push("defaultmale_mr1_000_bounds".into());
        Some("male")
    } else {
        None
    };
    if let Some(sex) = sex {
        for n in &lower {
            let cand = format!("char_bipedbounds_{sex}_{n}");
            if !sources.contains(&cand) {
                sources.push(cand);
            }
        }
    }
    let mut pieces = Vec::new();
    for src in &sources {
        pieces.extend(crate::hairexport::body_bound_pieces(a, all, src, glb_joints));
    }
    LiveBoundRig { pieces }
}

// ---------------------------------------------------------------------------
// 1. ClothSim — Real-time CPU XPBD/Verlet garment cloth solver
// ---------------------------------------------------------------------------

/// Tuning parameters for [`ClothSim`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClothSimConfig {
    /// Gravity acceleration along RAGE `+Z` (m/s², default `-9.8`).
    pub gravity_z: f32,
    /// Linear velocity damping rate (s⁻¹, default `2.5`).
    pub damping_rate: f32,
    /// Minimum fixed substeps per frame (`1..=4`, default `2`).
    pub substeps: usize,
    /// XPBD constraint projection iterations per substep (`1..=12`, default `4`).
    pub constraint_iters: usize,
    /// XPBD compliance for in-plane stretch edges (m/N, default `1e-5`).
    pub stretch_compliance: f32,
    /// XPBD compliance for diagonal shear edges (m/N, default `2e-4`).
    pub shear_compliance: f32,
    /// XPBD compliance for bend edges (m/N, default `2e-3`).
    pub bend_compliance: f32,
    /// Maximum pin-radius tether distance (metres) for a `CHANNEL_DEFAULT == 255`
    /// free particle relative to its kinematic skinned target (default `0.22`).
    pub max_pin_radius_m: f32,
    /// Aerodynamic wind acceleration scale (default `1.2`).
    pub wind_drag: f32,
    /// Spatial/temporal wind gust turbulence scale (`0..=2`, default `0.35`).
    pub turbulence: f32,
    /// Minimum surface clearance outside body/garment colliders (metres, default `0.004`).
    pub collision_margin: f32,
    /// Tangential velocity attenuation on collider contact (`0..=1`, default `0.25`).
    pub collision_friction: f32,
    /// Maximum particle speed (m/s, default `12.0`).
    pub max_velocity_mps: f32,
    /// Hard safety clamp on particle displacement from kinematic target (metres, default `0.60`).
    pub max_displacement_m: f32,
}

impl Default for ClothSimConfig {
    fn default() -> Self {
        Self {
            gravity_z: -9.8,
            damping_rate: 2.5,
            substeps: 2,
            constraint_iters: 4,
            stretch_compliance: 1.0e-5,
            shear_compliance: 2.0e-4,
            bend_compliance: 2.0e-3,
            max_pin_radius_m: 0.22,
            wind_drag: 1.2,
            turbulence: 0.35,
            collision_margin: 0.004,
            collision_friction: 0.25,
            max_velocity_mps: 12.0,
            max_displacement_m: 0.60,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeKind {
    Stretch,
    Shear,
    Bend,
}

#[derive(Debug, Clone, Copy)]
struct SimEdge {
    a: u16,
    b: u16,
    rest: f32,
    inv_k: f32,
    kind: EdgeKind,
}

/// Pre-resolved up-to-8-bone skinning influences for one cloth particle.
#[derive(Debug, Clone, Copy, Default)]
struct ResolvedSkin {
    joints: [u16; 8],
    weights: [f32; 8],
    count: u8,
}

impl ResolvedSkin {
    fn resolve(bind: &ParticleSkin, joint_by_hash: &HashMap<u32, u16>) -> Option<Self> {
        let mut out = Self::default();
        let mut sum = 0.0f32;
        for (&bh, &w) in bind.bones.iter().zip(&bind.weights) {
            if w == 0 || bh == 0 {
                continue;
            }
            let Some(&ji) = joint_by_hash.get(&bh) else { continue };
            let c = out.count as usize;
            if c < 8 {
                let wf = w as f32;
                out.joints[c] = ji;
                out.weights[c] = wf;
                out.count += 1;
                sum += wf;
            }
        }
        if out.count == 0 || sum <= 0.0 {
            return None;
        }
        let inv = 1.0 / sum;
        for w in out.weights.iter_mut().take(out.count as usize) {
            *w *= inv;
        }
        Some(out)
    }

    #[inline]
    fn eval(&self, skin_rage: &[Mat4]) -> Mat4 {
        if self.count == 0 || skin_rage.is_empty() {
            return Mat4::IDENTITY;
        }
        let mut cols = [Vec4::ZERO; 4];
        let mut w_sum = 0.0f32;
        for k in 0..self.count as usize {
            let ji = self.joints[k] as usize;
            let wf = self.weights[k];
            if wf <= 1e-6 {
                continue;
            }
            let Some(&m) = skin_rage.get(ji) else { continue };
            if !mat4_is_finite(&m) {
                continue;
            }
            w_sum += wf;
            cols[0] += m.x_axis * wf;
            cols[1] += m.y_axis * wf;
            cols[2] += m.z_axis * wf;
            cols[3] += m.w_axis * wf;
        }
        if w_sum <= 1e-6 {
            Mat4::IDENTITY
        } else {
            let inv = 1.0 / w_sum;
            Mat4::from_cols(cols[0] * inv, cols[1] * inv, cols[2] * inv, cols[3] * inv)
        }
    }
}

/// Real-time CPU XPBD/Verlet cloth simulator operating in RAGE Z-up metres.
#[derive(Debug, Clone)]
pub struct ClothSim {
    config: ClothSimConfig,
    rest_pos: Vec<Vec3>,
    pos: Vec<Vec3>,
    vel: Vec<Vec3>,
    kin: Vec<Vec3>,
    /// Normalized XPBD inverse mass (`0.0` = strictly pinned; positive ~ `1.0` around median).
    inv_mass: Vec<f32>,
    /// Normalized `[0..1]` per-particle freedom weight from `CHANNEL_DEFAULT` / `inv_mass`.
    pin_weights: Vec<f32>,
    /// Per-particle tether radius around `kin[i]` in metres (`0.0` = strictly pinned).
    pin_radii: Vec<f32>,
    /// Optional per-particle rest signed depth inside body colliders (`<= collision_margin`)
    /// so particles authored slightly inside a collider do not pop outward on frame 1.
    rest_depth: Vec<f32>,
    skins: Vec<ResolvedSkin>,
    edges: Vec<SimEdge>,
    quads: Vec<[u16; 4]>,
    tris: Vec<u32>,
    time: f32,
    initialized: bool,
    sleeping: bool,
    prev_anchor: Option<Vec3>,
    last_skin_hash: u64,
    last_wind_hash: u64,
    // Reusable scratch buffers to keep `step()` allocation-free.
    start_pos: Vec<Vec3>,
    hit_flags: Vec<bool>,
}

impl ClothSim {
    /// Build a live cloth simulator from a decoded `phVerletCloth` [`Set`] and
    /// the character skeleton's joint names (order matching `skin_rage`).
    pub fn new(set: &Set, joint_names: &[String], config: ClothSimConfig) -> Self {
        let n = set.particles.len();
        let joint_by_hash: HashMap<u32, u16> = joint_names
            .iter()
            .enumerate()
            .filter_map(|(i, name)| u16::try_from(i).ok().map(|idx| (crate::meta7a::joaat(name), idx)))
            .collect();

        let rest_pos: Vec<Vec3> = set
            .particles
            .iter()
            .map(|p| {
                let v = Vec3::new(p[0], p[1], p[2]);
                if v.is_finite() { v } else { Vec3::ZERO }
            })
            .collect();

        // Resolve pin weights from CHANNEL_DEFAULT -> CHANNEL_LEGACY -> inv_mass > 0.
        let ch = set.channel(cloth::CHANNEL_DEFAULT).or_else(|| set.channel(cloth::CHANNEL_LEGACY));
        let pin_weights: Vec<f32> = (0..n)
            .map(|i| {
                let raw_im = set.particles[i][3];
                let im_ok = raw_im.is_finite() && raw_im > 0.0;
                if let Some(c) = ch {
                    if let Some(&v) = c.values.get(i) {
                        return if im_ok { v as f32 / 255.0 } else { 0.0 };
                    }
                }
                if im_ok { 1.0 } else { 0.0 }
            })
            .collect();

        // Normalize positive inverse masses around their median so XPBD compliance
        // values stay well-conditioned across both heavy and lightweight fabrics.
        let mut pos_im: Vec<f32> = set
            .particles
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let im = p[3];
                (pin_weights[i] > 1e-4 && im.is_finite() && im > 0.0).then_some(im)
            })
            .collect();
        pos_im.sort_by(|a, b| a.total_cmp(b));
        let median_im = if pos_im.is_empty() { 1.0 } else { pos_im[pos_im.len() / 2].max(1e-4) };

        let max_pin = config.max_pin_radius_m.max(0.0);
        let mut inv_mass = Vec::with_capacity(n);
        let mut pin_radii = Vec::with_capacity(n);
        for i in 0..n {
            let pw = pin_weights[i];
            let raw_im = set.particles[i][3];
            if pw <= 1e-4 || !raw_im.is_finite() || raw_im <= 0.0 {
                inv_mass.push(0.0);
                pin_radii.push(0.0);
            } else {
                inv_mass.push((raw_im / median_im).clamp(0.1, 10.0));
                pin_radii.push(pw * max_pin);
            }
        }

        // Pre-resolve 8-bone skinning (garment_bindings preferred, body_bindings fallback).
        let skins: Vec<ResolvedSkin> = (0..n)
            .map(|i| {
                set.garment_bindings
                    .get(i)
                    .and_then(|b| ResolvedSkin::resolve(b, &joint_by_hash))
                    .or_else(|| set.body_bindings.get(i).and_then(|b| ResolvedSkin::resolve(b, &joint_by_hash)))
                    .unwrap_or_default()
            })
            .collect();

        // Extract non-padding stretch / shear / bend constraint edges.
        let n_stretch = set.n_stretch as usize;
        let n_shear = set.n_shear as usize;
        let has_partition = n_stretch + n_shear + set.n_bend as usize > 0;
        let mut edges = Vec::with_capacity(set.edges.len());
        let mut real_idx = 0usize;
        for e in &set.edges {
            if e.is_padding() {
                continue;
            }
            let (a, b) = (e.a as usize, e.b as usize);
            if a >= n || b >= n || a == b {
                real_idx += 1;
                continue;
            }
            // Skip constraints between two strictly pinned particles.
            if inv_mass[a] <= 0.0 && inv_mass[b] <= 0.0 {
                real_idx += 1;
                continue;
            }
            let rest = if e.rest.is_finite() && e.rest > 1e-5 {
                e.rest
            } else {
                rest_pos[a].distance(rest_pos[b])
            };
            if rest <= 1e-5 || !rest.is_finite() {
                real_idx += 1;
                continue;
            }
            let kind = if !has_partition || real_idx < n_stretch {
                EdgeKind::Stretch
            } else if real_idx < n_stretch + n_shear {
                EdgeKind::Shear
            } else {
                EdgeKind::Bend
            };
            let inv_k = if e.k.is_finite() && e.k > 1e-3 { (1.0 / e.k).clamp(0.25, 4.0) } else { 1.0 };
            edges.push(SimEdge {
                a: e.a,
                b: e.b,
                rest,
                inv_k,
                kind,
            });
            real_idx += 1;
        }

        let quads = set.quads.clone();
        let tris = set.triangles(0);

        Self {
            config,
            pos: rest_pos.clone(),
            vel: vec![Vec3::ZERO; n],
            kin: rest_pos.clone(),
            rest_pos,
            inv_mass,
            pin_weights,
            pin_radii,
            rest_depth: vec![config.collision_margin; n],
            skins,
            edges,
            quads,
            tris,
            time: 0.0,
            initialized: false,
            sleeping: false,
            prev_anchor: None,
            last_skin_hash: 0,
            last_wind_hash: 0,
            start_pos: vec![Vec3::ZERO; n],
            hit_flags: vec![false; n],
        }
    }

    /// Record rest-pose signed depths against the bind-pose collider set so
    /// particles authored slightly inside a collider do not pop outward on frame 1.
    pub fn set_rest_colliders(&mut self, rest_colliders: &Colliders) {
        let margin = self.config.collision_margin;
        for (d, p) in self.rest_depth.iter_mut().zip(&self.rest_pos) {
            let sd = rest_colliders.dist(p.to_array());
            *d = if sd.is_finite() && sd < margin { sd.max(-0.04) } else { margin };
        }
    }

    pub fn config(&self) -> &ClothSimConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut ClothSimConfig {
        self.sleeping = false;
        &mut self.config
    }

    pub fn particle_count(&self) -> usize {
        self.pos.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub fn is_sleeping(&self) -> bool {
        self.sleeping
    }

    /// Current simulated particle positions in RAGE Z-up metres.
    pub fn positions_rage(&self) -> &[Vec3] {
        &self.pos
    }

    /// Current kinematic (zero-physics skinned) particle positions in RAGE Z-up metres.
    pub fn kinematic_rage(&self) -> &[Vec3] {
        &self.kin
    }

    /// Bind-pose particle positions in RAGE Z-up metres.
    pub fn rest_positions_rage(&self) -> &[Vec3] {
        &self.rest_pos
    }

    /// Per-particle tether radii in metres (`0.0` = strictly pinned).
    pub fn pin_radii(&self) -> &[f32] {
        &self.pin_radii
    }

    /// Normalized per-particle `[0..1]` pin weights (`0.0` = pinned, `1.0` = free).
    pub fn pin_weights(&self) -> &[f32] {
        &self.pin_weights
    }

    /// Normalized XPBD inverse masses (`0.0` = pinned).
    pub fn inv_masses(&self) -> &[f32] {
        &self.inv_mass
    }

    pub fn quads(&self) -> &[[u16; 4]] {
        &self.quads
    }

    pub fn triangles(&self) -> &[u32] {
        &self.tris
    }

    /// Snap cloth particles cleanly to the current kinematic skinned pose with zero velocity.
    pub fn reset(&mut self, skin_rage: &[Mat4]) {
        self.update_kinematic(skin_rage);
        self.pos.copy_from_slice(&self.kin);
        self.vel.fill(Vec3::ZERO);
        self.prev_anchor = self.anchor_centroid();
        self.initialized = true;
        self.sleeping = false;
        self.time = 0.0;
    }

    fn update_kinematic(&mut self, skin_rage: &[Mat4]) {
        for i in 0..self.rest_pos.len() {
            let m = self.skins[i].eval(skin_rage);
            let p = m.transform_point3(self.rest_pos[i]);
            self.kin[i] = if p.is_finite() { p } else { self.rest_pos[i] };
        }
    }

    fn anchor_centroid(&self) -> Option<Vec3> {
        if self.kin.is_empty() {
            return None;
        }
        let mut acc = Vec3::ZERO;
        let mut count = 0usize;
        for (i, &k) in self.kin.iter().enumerate() {
            if self.inv_mass[i] <= 0.0 {
                acc += k;
                count += 1;
            }
        }
        if count > 0 {
            Some(acc / count as f32)
        } else {
            Some(self.kin.iter().copied().sum::<Vec3>() / self.kin.len() as f32)
        }
    }

    /// Advance the cloth simulation by `frame_dt` seconds.
    ///
    /// Returns `true` when particle positions were updated, or `false` when the
    /// simulation is empty, `frame_dt <= 0`, or the cloth is asleep with static inputs.
    pub fn step(
        &mut self,
        frame_dt: f32,
        skin_rage: &[Mat4],
        wind_rage: Vec3,
        colliders: Option<&Colliders>,
    ) -> bool {
        if self.pos.is_empty() || !frame_dt.is_finite() || frame_dt <= 0.0 {
            return false;
        }
        let dt_total = frame_dt.clamp(1.0 / 240.0, 1.0 / 30.0);
        let wind = if wind_rage.is_finite() { wind_rage } else { Vec3::ZERO };
        let skin_h = hash_mats(skin_rage);
        let wind_h = hash_vec3(wind);
        let moving = !self.initialized
            || skin_h != self.last_skin_hash
            || wind_h != self.last_wind_hash
            || wind.length_squared() > 1e-6;
        if self.sleeping && !moving {
            return false;
        }
        self.sleeping = false;
        self.last_skin_hash = skin_h;
        self.last_wind_hash = wind_h;

        self.update_kinematic(skin_rage);

        // First frame or teleport guard (e.g. clip switch / timeline scrub).
        let anchor = self.anchor_centroid();
        if !self.initialized {
            self.pos.copy_from_slice(&self.kin);
            self.vel.fill(Vec3::ZERO);
            self.initialized = true;
            self.prev_anchor = anchor;
        } else if let (Some(cur), Some(prev)) = (anchor, self.prev_anchor) {
            if cur.distance_squared(prev) > 0.45 * 0.45 {
                self.pos.copy_from_slice(&self.kin);
                self.vel.fill(Vec3::ZERO);
            }
            self.prev_anchor = Some(cur);
        }

        let min_sub = self.config.substeps.clamp(1, 4);
        let substeps = ((dt_total * 120.0).ceil() as usize).clamp(min_sub, 4);
        let dt = dt_total / substeps as f32;
        let mut max_moved = 0.0f32;
        for _ in 0..substeps {
            self.time += dt;
            let moved = self.step_sub(dt, wind, colliders);
            max_moved = max_moved.max(moved);
        }

        if !moving && max_moved < 1.5e-5 {
            self.sleeping = true;
        }
        true
    }

    fn step_sub(&mut self, dt: f32, wind: Vec3, colliders: Option<&Colliders>) -> f32 {
        let n = self.pos.len();
        let cfg = self.config;
        let inv_dt = 1.0 / dt;
        let inv_dt2 = inv_dt * inv_dt;
        let damp = (1.0 - dt * cfg.damping_rate.max(0.0)).clamp(0.0, 1.0);
        let grav = Vec3::new(0.0, 0.0, cfg.gravity_z);
        let wind_on = wind.length_squared() > 1e-6 && cfg.wind_drag > 0.0;
        let v_max = cfg.max_velocity_mps.clamp(0.5, 50.0);
        let disp_max = cfg.max_displacement_m.clamp(0.05, 5.0);
        let friction = cfg.collision_friction.clamp(0.0, 0.98);
        let iters = cfg.constraint_iters.clamp(1, 12);

        let a_stretch = cfg.stretch_compliance.max(0.0) * inv_dt2;
        let a_shear = cfg.shear_compliance.max(0.0) * inv_dt2;
        let a_bend = cfg.bend_compliance.max(0.0) * inv_dt2;

        // 1. Predict positions with gravity, turbulent wind, and velocity damping.
        self.start_pos.copy_from_slice(&self.pos);
        self.hit_flags.fill(false);

        for i in 0..n {
            if self.inv_mass[i] <= 0.0 {
                self.pos[i] = self.kin[i];
                self.vel[i] = Vec3::ZERO;
                continue;
            }
            if !self.pos[i].is_finite() || !self.vel[i].is_finite() {
                self.pos[i] = self.kin[i];
                self.vel[i] = Vec3::ZERO;
            }
            let mut acc = grav;
            if wind_on {
                let gust = turbulent_wind(wind, self.pos[i], self.time, cfg.turbulence);
                let rel_v = gust - self.vel[i];
                acc += rel_v * cfg.wind_drag;
            }
            let v = (self.vel[i] * damp + acc * dt).clamp_length_max(v_max);
            self.vel[i] = v;
            self.pos[i] += v * dt;
        }

        // 2. Iterative XPBD edge constraints + pin-radius tether clamp + colliders.
        for iter in 0..iters {
            for e in &self.edges {
                let (ia, ib) = (e.a as usize, e.b as usize);
                let wa = self.inv_mass[ia];
                let wb = self.inv_mass[ib];
                let w_tot = wa + wb;
                if w_tot <= 0.0 {
                    continue;
                }
                let pa = self.pos[ia];
                let pb = self.pos[ib];
                let diff = pb - pa;
                let len = diff.length();
                if len <= 1e-7 || !len.is_finite() {
                    continue;
                }
                let alpha = match e.kind {
                    EdgeKind::Stretch => a_stretch * e.inv_k,
                    EdgeKind::Shear => a_shear * e.inv_k,
                    EdgeKind::Bend => a_bend * e.inv_k,
                };
                let c = len - e.rest;
                let lambda = c / (w_tot + alpha);
                let corr = diff * (lambda / len);
                if wa > 0.0 {
                    self.pos[ia] = pa + corr * wa;
                }
                if wb > 0.0 {
                    self.pos[ib] = pb - corr * wb;
                }
            }

            // Pin-radius tether clamp keeps every free particle within its authored
            // freedom radius around its live skinned target.
            for i in 0..n {
                if self.inv_mass[i] <= 0.0 {
                    self.pos[i] = self.kin[i];
                    continue;
                }
                let r = self.pin_radii[i];
                if r > 0.0 {
                    let delta = self.pos[i] - self.kin[i];
                    let d2 = delta.length_squared();
                    if d2 > r * r {
                        self.pos[i] = self.kin[i] + delta * (r / d2.sqrt());
                    }
                }
            }

            // Run collider push-out on the last two iterations (and always on iter 0 if single).
            if let Some(col) = colliders {
                if iter + 2 >= iters {
                    for i in 0..n {
                        if self.inv_mass[i] <= 0.0 {
                            continue;
                        }
                        let margin = self.rest_depth[i].min(cfg.collision_margin);
                        let p_arr = self.pos[i].to_array();
                        let pushed = col.push_out_margin(p_arr, margin);
                        let pv = Vec3::from_array(pushed);
                        if pv.is_finite() && pv.distance_squared(self.pos[i]) > 1e-10 {
                            self.pos[i] = pv;
                            self.hit_flags[i] = true;
                        }
                    }
                }
            }
        }

        // 3. Hard NaN/Inf + runaway explosion guard, then derive post-constraint velocities.
        let mut max_moved = 0.0f32;
        for i in 0..n {
            if self.inv_mass[i] <= 0.0 {
                self.pos[i] = self.kin[i];
                self.vel[i] = Vec3::ZERO;
                continue;
            }
            if !self.pos[i].is_finite() {
                self.pos[i] = self.kin[i];
                self.vel[i] = Vec3::ZERO;
                continue;
            }
            let off = self.pos[i] - self.kin[i];
            let d2 = off.length_squared();
            if d2 > disp_max * disp_max {
                self.pos[i] = self.kin[i] + off * (disp_max / d2.sqrt());
            }
            let disp = self.pos[i] - self.start_pos[i];
            let moved = disp.length();
            if moved.is_finite() {
                max_moved = max_moved.max(moved);
            }
            let mut v_new = disp * inv_dt;
            if self.hit_flags[i] {
                v_new *= 1.0 - friction;
            }
            self.vel[i] = if v_new.is_finite() {
                v_new.clamp_length_max(v_max)
            } else {
                Vec3::ZERO
            };
        }
        max_moved
    }
}

#[inline]
fn turbulent_wind(wind: Vec3, p: Vec3, t: f32, turb: f32) -> Vec3 {
    let speed = wind.length();
    if speed < 1e-4 {
        return Vec3::ZERO;
    }
    let dir = wind / speed;
    let phase = p.x * 3.1 + p.y * 2.7 + p.z * 2.3 - t * (2.5 + speed * 0.45);
    let gust = 0.85 + 0.30 * (phase.sin() * 0.65 + (phase * 1.9 + 1.1).cos() * 0.35);
    let mut side = Vec3::Z.cross(dir);
    if side.length_squared() < 1e-4 {
        side = Vec3::X;
    } else {
        side = side.normalize();
    }
    let up = dir.cross(side);
    let flutter = turb.clamp(0.0, 2.0) * speed * 0.28;
    let s1 = (phase * 1.37 + p.z * 4.0).sin();
    let s2 = (phase * 0.83 - p.x * 3.5).cos();
    wind * gust + (side * s1 + up * (s2 * 0.5)) * flutter
}

// ---------------------------------------------------------------------------
// 2. ClothCageBind — Render-mesh <-> phVerletCloth surface cage binder
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct CageLink {
    tri: [u32; 3],
    bary: [f32; 3],
    /// Local offset of the rest render vertex in the triangle's orthonormal rest
    /// frame `[T, B, N]` (captures both normal thickness and tangential overhang).
    local_off: Vec3,
    /// Smooth `[0..1]` blend weight (`0.0` = pure standard skinning, `1.0` = full cloth cage).
    alpha: f32,
}

/// Binds each vertex of a garment render mesh to the nearest `phVerletCloth`
/// surface triangle with smooth distance and pin-seam falloff back to standard
/// skeletal skinning.
///
/// Uses a delta-cage formulation (`p_out = p_skinned + alpha * (p_cage_sim - p_cage_kin)`),
/// guaranteeing exact bind-pose identity when `sim_pos == kin_pos` and zero seam
/// cracks where cloth transitions into pinned garment regions.
#[derive(Debug, Clone)]
pub struct ClothCageBind {
    links: Vec<CageLink>,
    bound_count: usize,
}

impl ClothCageBind {
    /// Bind RAGE Z-up garment mesh rest positions to a `phVerletCloth` surface.
    ///
    /// `max_bind_dist_m` controls the maximum distance (typically `0.04..0.08` m)
    /// beyond which mesh vertices fall back smoothly (`alpha -> 0`) to standard skinning.
    pub fn bind(
        mesh_rest_pos_rage: &[[f32; 3]],
        rest_particles_rage: &[[f32; 3]],
        tris: &[u32],
        pin_radii: &[f32],
        max_bind_dist_m: f32,
    ) -> Self {
        let max_dist = max_bind_dist_m.max(1e-3);
        let max_dist2 = max_dist * max_dist;
        let n_verts = mesh_rest_pos_rage.len();
        let n_parts = rest_particles_rage.len();
        if n_verts == 0 || n_parts < 3 || tris.len() < 3 {
            return Self {
                links: vec![
                    CageLink {
                        tri: [0; 3],
                        bary: [1.0, 0.0, 0.0],
                        local_off: Vec3::ZERO,
                        alpha: 0.0,
                    };
                    n_verts
                ],
                bound_count: 0,
            };
        }

        // Precompute valid non-degenerate triangles and spatial hash grid.
        struct TriCache {
            idx: [u32; 3],
            a: Vec3,
            b: Vec3,
            c: Vec3,
            frame: Mat3,
            pin: [f32; 3],
        }
        let cell = max_dist.max(0.02);
        let inv_cell = 1.0 / cell;
        let mut grid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
        let mut tri_list: Vec<TriCache> = Vec::with_capacity(tris.len() / 3);

        for chunk in tris.chunks_exact(3) {
            let (ia, ib, ic) = (chunk[0] as usize, chunk[1] as usize, chunk[2] as usize);
            if ia >= n_parts || ib >= n_parts || ic >= n_parts || ia == ib || ib == ic || ia == ic {
                continue;
            }
            let a = Vec3::from_array(rest_particles_rage[ia]);
            let b = Vec3::from_array(rest_particles_rage[ib]);
            let c = Vec3::from_array(rest_particles_rage[ic]);
            let Some(frame) = tri_frame(a, b, c) else { continue };
            let pin = [
                pin_radii.get(ia).copied().unwrap_or(0.0),
                pin_radii.get(ib).copied().unwrap_or(0.0),
                pin_radii.get(ic).copied().unwrap_or(0.0),
            ];
            let ti = tri_list.len();
            tri_list.push(TriCache {
                idx: [chunk[0], chunk[1], chunk[2]],
                a,
                b,
                c,
                frame,
                pin,
            });
            let lo = a.min(b).min(c) - Vec3::splat(max_dist);
            let hi = a.max(b).max(c) + Vec3::splat(max_dist);
            let c0 = (
                (lo.x * inv_cell).floor() as i32,
                (lo.y * inv_cell).floor() as i32,
                (lo.z * inv_cell).floor() as i32,
            );
            let c1 = (
                (hi.x * inv_cell).floor() as i32,
                (hi.y * inv_cell).floor() as i32,
                (hi.z * inv_cell).floor() as i32,
            );
            // Cap per-triangle grid span to avoid pathological giant triangles flooding the map.
            if (c1.0 - c0.0) <= 24 && (c1.1 - c0.1) <= 24 && (c1.2 - c0.2) <= 24 {
                for gx in c0.0..=c1.0 {
                    for gy in c0.1..=c1.1 {
                        for gz in c0.2..=c1.2 {
                            grid.entry((gx, gy, gz)).or_default().push(ti);
                        }
                    }
                }
            }
        }

        let mut links = Vec::with_capacity(n_verts);
        let mut bound_count = 0usize;
        for &p_arr in mesh_rest_pos_rage {
            let p = Vec3::from_array(p_arr);
            if !p.is_finite() {
                links.push(CageLink {
                    tri: [0; 3],
                    bary: [1.0, 0.0, 0.0],
                    local_off: Vec3::ZERO,
                    alpha: 0.0,
                });
                continue;
            }
            let key = (
                (p.x * inv_cell).floor() as i32,
                (p.y * inv_cell).floor() as i32,
                (p.z * inv_cell).floor() as i32,
            );
            let mut best_d2 = max_dist2;
            let mut best: Option<(usize, [f32; 3], Vec3)> = None;
            if let Some(cands) = grid.get(&key) {
                for &ti in cands {
                    let t = &tri_list[ti];
                    let (q, bary) = closest_point_on_tri(p, t.a, t.b, t.c);
                    let d2 = p.distance_squared(q);
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best = Some((ti, bary, q));
                    }
                }
            }
            if let Some((ti, bary, q)) = best {
                let t = &tri_list[ti];
                let d = best_d2.sqrt();
                let td = (1.0 - d / max_dist).clamp(0.0, 1.0);
                // Smooth C1 Hermite falloff over bind distance.
                let w_dist = td * td * (3.0 - 2.0 * td);
                let r_interp = bary[0] * t.pin[0] + bary[1] * t.pin[1] + bary[2] * t.pin[2];
                // Smooth ramp out of strictly pinned seams (0 -> 0, >= 1.5 cm -> 1).
                let w_pin = if r_interp <= 1e-5 {
                    0.0
                } else {
                    (r_interp / 0.015).clamp(0.0, 1.0)
                };
                let alpha = w_dist * w_pin;
                if alpha > 1e-5 {
                    bound_count += 1;
                }
                let local_off = t.frame.transpose() * (p - q);
                links.push(CageLink {
                    tri: t.idx,
                    bary,
                    local_off,
                    alpha,
                });
            } else {
                links.push(CageLink {
                    tri: [0; 3],
                    bary: [1.0, 0.0, 0.0],
                    local_off: Vec3::ZERO,
                    alpha: 0.0,
                });
            }
        }

        Self { links, bound_count }
    }

    /// Convenience constructor taking glTF Y-up garment mesh rest positions
    /// directly and binding against a [`ClothSim`]'s rest cloth surface.
    pub fn bind_yup(mesh_rest_pos_yup: &[[f32; 3]], sim: &ClothSim, max_bind_dist_m: f32) -> Self {
        let mesh_rage: Vec<[f32; 3]> = mesh_rest_pos_yup.iter().copied().map(yup_to_rage).collect();
        let parts_rage: Vec<[f32; 3]> = sim.rest_positions_rage().iter().map(|v| v.to_array()).collect();
        Self::bind(&mesh_rage, &parts_rage, sim.triangles(), sim.pin_radii(), max_bind_dist_m)
    }

    /// Number of mesh vertices with non-zero cloth influence (`alpha > 0`).
    pub fn bound_count(&self) -> usize {
        self.bound_count
    }

    /// Total number of mesh vertices covered by this binder.
    pub fn vertex_count(&self) -> usize {
        self.links.len()
    }

    /// True if at least one mesh vertex will deform with the cloth cage.
    pub fn has_active_verts(&self) -> bool {
        self.bound_count > 0
    }

    /// Per-vertex blend weights (`0.0` = standard skinning, `1.0` = full cloth cage).
    pub fn vertex_alpha(&self, idx: usize) -> f32 {
        self.links.get(idx).map_or(0.0, |l| l.alpha)
    }

    #[inline]
    fn cage_delta_rage(&self, link: &CageLink, sim_pos: &[Vec3], kin_pos: &[Vec3]) -> Vec3 {
        if link.alpha <= 1e-5 {
            return Vec3::ZERO;
        }
        let (ia, ib, ic) = (link.tri[0] as usize, link.tri[1] as usize, link.tri[2] as usize);
        if ia >= sim_pos.len()
            || ib >= sim_pos.len()
            || ic >= sim_pos.len()
            || ia >= kin_pos.len()
            || ib >= kin_pos.len()
            || ic >= kin_pos.len()
        {
            return Vec3::ZERO;
        }
        let (sa, sb, sc) = (sim_pos[ia], sim_pos[ib], sim_pos[ic]);
        let (ka, kb, kc) = (kin_pos[ia], kin_pos[ib], kin_pos[ic]);
        let [u, v, w] = link.bary;
        let q_sim = sa * u + sb * v + sc * w;
        let q_kin = ka * u + kb * v + kc * w;
        let off_sim = tri_frame(sa, sb, sc).map_or(Vec3::ZERO, |f| f * link.local_off);
        let off_kin = tri_frame(ka, kb, kc).map_or(Vec3::ZERO, |f| f * link.local_off);
        let delta = (q_sim + off_sim) - (q_kin + off_kin);
        if delta.is_finite() { delta * link.alpha } else { Vec3::ZERO }
    }

    /// Deform world-space RAGE Z-up skinned mesh positions and recompute smooth
    /// area-weighted vertex normals.
    ///
    /// When `sim_pos == kin_pos`, `out_pos` matches `skinned_pos_rage` identically.
    pub fn deform_world_rage(
        &self,
        sim_pos: &[Vec3],
        kin_pos: &[Vec3],
        skinned_pos_rage: &[[f32; 3]],
        indices: &[u32],
        out_pos: &mut Vec<[f32; 3]>,
        out_nrm: &mut Vec<[f32; 3]>,
    ) {
        let n = skinned_pos_rage.len().min(self.links.len());
        out_pos.resize(n, [0.0; 3]);
        for i in 0..n {
            let base = Vec3::from_array(skinned_pos_rage[i]);
            let delta = self.cage_delta_rage(&self.links[i], sim_pos, kin_pos);
            let p = base + delta;
            out_pos[i] = if p.is_finite() { p.to_array() } else { skinned_pos_rage[i] };
        }
        compute_smooth_normals_into(out_pos, indices, [0.0, 0.0, 1.0], out_nrm);
    }

    /// Deform world-space glTF Y-up skinned mesh positions and recompute smooth
    /// area-weighted vertex normals.
    pub fn deform_world_yup(
        &self,
        sim_pos_rage: &[Vec3],
        kin_pos_rage: &[Vec3],
        skinned_pos_yup: &[[f32; 3]],
        indices: &[u32],
        out_pos_yup: &mut Vec<[f32; 3]>,
        out_nrm_yup: &mut Vec<[f32; 3]>,
    ) {
        let n = skinned_pos_yup.len().min(self.links.len());
        out_pos_yup.resize(n, [0.0; 3]);
        for i in 0..n {
            let base = Vec3::from_array(skinned_pos_yup[i]);
            let delta_rage = self.cage_delta_rage(&self.links[i], sim_pos_rage, kin_pos_rage);
            let delta_yup = Vec3::from_array(rage_to_yup(delta_rage.to_array()));
            let p = base + delta_yup;
            out_pos_yup[i] = if p.is_finite() { p.to_array() } else { skinned_pos_yup[i] };
        }
        compute_smooth_normals_into(out_pos_yup, indices, [0.0, 1.0, 0.0], out_nrm_yup);
    }

    /// Compute bind-space glTF Y-up vertex positions and normals ready for direct
    /// upload to a GPU-skinned vertex buffer (`ren.write_vertices`) while the
    /// vertex shader continues applying `skin_yup`.
    ///
    /// Vertices with `alpha == 0` are copied verbatim from `bind_pos_yup` /
    /// `bind_nrm_yup`; vertices with `alpha > 0` land at the exact simulated
    /// world surface after GPU skinning.
    #[allow(clippy::too_many_arguments)]
    pub fn deform_bind_yup(
        &self,
        sim_pos_rage: &[Vec3],
        kin_pos_rage: &[Vec3],
        bind_pos_yup: &[[f32; 3]],
        bind_nrm_yup: &[[f32; 3]],
        joints: &[[u16; 4]],
        weights: &[[f32; 4]],
        indices: &[u32],
        skin_yup: &[Mat4],
        out_pos_yup: &mut Vec<[f32; 3]>,
        out_nrm_yup: &mut Vec<[f32; 3]>,
    ) {
        let n = bind_pos_yup.len().min(self.links.len());
        out_pos_yup.resize(n, [0.0; 3]);
        out_nrm_yup.resize(n, [0.0, 1.0, 0.0]);

        let mut world_pos = vec![[0.0f32; 3]; n];
        let mut skin_mats = vec![Mat4::IDENTITY; n];

        for i in 0..n {
            let s = eval_mesh_skin4(joints.get(i), weights.get(i), skin_yup);
            skin_mats[i] = s;
            let p_kin = s.transform_point3(Vec3::from_array(bind_pos_yup[i]));
            let link = &self.links[i];
            if link.alpha <= 1e-5 {
                world_pos[i] = p_kin.to_array();
                out_pos_yup[i] = bind_pos_yup[i];
                continue;
            }
            let delta_rage = self.cage_delta_rage(link, sim_pos_rage, kin_pos_rage);
            if delta_rage.length_squared() <= 1e-12 {
                world_pos[i] = p_kin.to_array();
                out_pos_yup[i] = bind_pos_yup[i];
                continue;
            }
            let delta_yup = Vec3::from_array(rage_to_yup(delta_rage.to_array()));
            let p_world = p_kin + delta_yup;
            world_pos[i] = p_world.to_array();
            let p_bind = if s.determinant().abs() > 1e-6 {
                s.inverse().transform_point3(p_world)
            } else {
                Vec3::from_array(bind_pos_yup[i]) + delta_yup
            };
            out_pos_yup[i] = if p_bind.is_finite() { p_bind.to_array() } else { bind_pos_yup[i] };
        }

        let mut world_nrm = Vec::new();
        compute_smooth_normals_into(&world_pos, indices, [0.0, 1.0, 0.0], &mut world_nrm);

        for i in 0..n {
            let fallback = bind_nrm_yup.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
            let alpha = self.links[i].alpha;
            if alpha <= 1e-5 {
                out_nrm_yup[i] = fallback;
                continue;
            }
            let s3 = Mat3::from_mat4(skin_mats[i]);
            let n_kin_world = (s3 * Vec3::from_array(fallback)).normalize_or_zero();
            let n_sim_world = Vec3::from_array(world_nrm[i]);
            let n_blend_world = n_kin_world.lerp(n_sim_world, alpha).normalize_or_zero();
            let n_bind = if s3.determinant().abs() > 1e-6 {
                (s3.inverse() * n_blend_world).normalize_or_zero()
            } else {
                n_blend_world
            };
            out_nrm_yup[i] = if n_bind.is_finite() && n_bind.length_squared() > 0.25 {
                n_bind.to_array()
            } else {
                fallback
            };
        }
    }
}

#[inline]
fn eval_mesh_skin4(joints: Option<&[u16; 4]>, weights: Option<&[f32; 4]>, skin_yup: &[Mat4]) -> Mat4 {
    let (Some(js), Some(ws)) = (joints, weights) else {
        return Mat4::IDENTITY;
    };
    if skin_yup.is_empty() {
        return Mat4::IDENTITY;
    }
    let mut cols = [Vec4::ZERO; 4];
    let mut sum = 0.0f32;
    for k in 0..4 {
        let wf = ws[k];
        if wf <= 1e-6 {
            continue;
        }
        let Some(&m) = skin_yup.get(js[k] as usize) else { continue };
        if !mat4_is_finite(&m) {
            continue;
        }
        sum += wf;
        cols[0] += m.x_axis * wf;
        cols[1] += m.y_axis * wf;
        cols[2] += m.z_axis * wf;
        cols[3] += m.w_axis * wf;
    }
    if sum <= 1e-6 {
        Mat4::IDENTITY
    } else {
        let inv = 1.0 / sum;
        Mat4::from_cols(cols[0] * inv, cols[1] * inv, cols[2] * inv, cols[3] * inv)
    }
}

#[inline]
fn tri_frame(a: Vec3, b: Vec3, c: Vec3) -> Option<Mat3> {
    let e1 = b - a;
    let e2 = c - a;
    let n = e1.cross(e2);
    let n2 = n.length_squared();
    let t2 = e1.length_squared();
    if n2 <= 1e-14 || t2 <= 1e-14 {
        return None;
    }
    let t = e1 / t2.sqrt();
    let nv = n / n2.sqrt();
    let bv = nv.cross(t);
    Some(Mat3::from_cols(t, bv, nv))
}

/// Exact closest point on triangle `(a, b, c)` returning `(closest_point, [u, v, w])`
/// with `u + v + w == 1` and `u, v, w >= 0` (Ericson, Real-Time Collision Detection).
fn closest_point_on_tri(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (Vec3, [f32; 3]) {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0]);
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (a + ab * v, [1.0 - v, v, 0.0]);
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (a + ac * w, [1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (b + (c - b) * w, [0.0, 1.0 - w, w]);
    }
    let denom = 1.0 / (va + vb + vc).max(1e-12);
    let v = vb * denom;
    let w = vc * denom;
    let u = (1.0 - v - w).max(0.0);
    (a * u + b * v + c * w, [u, v, w])
}

/// Compute smooth area-weighted vertex normals for a triangle mesh.
pub fn compute_smooth_normals_into(pos: &[[f32; 3]], indices: &[u32], fallback: [f32; 3], out: &mut Vec<[f32; 3]>) {
    let n = pos.len();
    let mut acc = vec![Vec3::ZERO; n];
    for t in indices.chunks_exact(3) {
        let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
        if a >= n || b >= n || c >= n {
            continue;
        }
        let pa = Vec3::from_array(pos[a]);
        let pb = Vec3::from_array(pos[b]);
        let pc = Vec3::from_array(pos[c]);
        let fnrm = (pb - pa).cross(pc - pa);
        if fnrm.is_finite() {
            acc[a] += fnrm;
            acc[b] += fnrm;
            acc[c] += fnrm;
        }
    }
    out.resize(n, fallback);
    for (dst, v) in out.iter_mut().zip(acc) {
        *dst = if v.length_squared() > 1e-12 && v.is_finite() {
            v.normalize().to_array()
        } else {
            fallback
        };
    }
}

// ---------------------------------------------------------------------------
// 3. SecondaryBoneSim — Generic opt-in `SEC_*` angular spring solver
// ---------------------------------------------------------------------------

/// Tuning parameters for [`SecondaryBoneSim`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SecondaryBoneConfig {
    /// Angular spring stiffness `ω_n²` (rad/s², default `95.0`).
    pub stiffness: f32,
    /// Damping ratio `ζ` (`1.0` = critically damped, default `0.88`).
    pub damping_ratio: f32,
    /// Inertial coupling scale from bone linear acceleration (default `0.45`).
    pub inertia_scale: f32,
    /// Subtle gravity sag factor along `-Y` in glTF Y-up space (default `0.06`).
    pub gravity_sag: f32,
    /// Maximum angular deflection in degrees (always clamped `<= 25.0°`).
    pub max_angle_deg: f32,
}

impl Default for SecondaryBoneConfig {
    fn default() -> Self {
        Self {
            stiffness: 95.0,
            damping_ratio: 0.88,
            inertia_scale: 0.45,
            gravity_sag: 0.06,
            max_angle_deg: MAX_SECONDARY_ANGLE_DEG,
        }
    }
}

#[derive(Debug, Clone)]
struct SecondaryJointState {
    joint_idx: usize,
    /// Unit bone lever direction in bone-local frame.
    rest_dir_local: Vec3,
    /// Effective pendulum lever length (metres).
    lever_len: f32,
    /// Current axis-angle deflection in bone-local frame (radians, orthogonal to `rest_dir_local`).
    rot_offset: Vec3,
    /// Angular velocity in bone-local frame (rad/s).
    ang_vel: Vec3,
    /// Previous frame world position of the bone origin (for inertial acceleration).
    prev_world_pos: Option<Vec3>,
    /// Previous frame world linear velocity of the bone origin.
    prev_world_vel: Vec3,
}

/// Generic, opt-in critically-damped angular spring solver for `SEC_*` secondary
/// bones in any skeleton (strictly prefix-matched `SEC_*`, zero hardcoded bone
/// or character names, clamped deflection `<= 25°`).
#[derive(Debug, Clone)]
pub struct SecondaryBoneSim {
    config: SecondaryBoneConfig,
    /// Discovered `SEC_*` joints in topological (parent-before-child) order.
    joints: Vec<SecondaryJointState>,
    /// Lookup from skeleton joint index -> index in `self.joints` (if `SEC_*`).
    sec_slot: Vec<Option<usize>>,
    /// All skeleton joint indices in topological order for clean child propagation.
    topo_order: Vec<usize>,
    parents: Vec<Option<usize>>,
}

impl SecondaryBoneSim {
    /// Discover all `SEC_*` joints in a skeleton and build a spring solver.
    ///
    /// Returns `None` when the skeleton contains no `SEC_*` bones.
    pub fn new(
        joint_names: &[String],
        parents: &[Option<usize>],
        bind_world_yup: &[Mat4],
        config: SecondaryBoneConfig,
    ) -> Option<Self> {
        let n = joint_names.len();
        if n == 0 || parents.len() != n || bind_world_yup.len() != n {
            return None;
        }

        // Compute topological depth for deterministic parent-before-child ordering.
        let mut depth = vec![0usize; n];
        for i in 0..n {
            let mut d = 0usize;
            let mut cur = parents[i];
            let mut guard = 0usize;
            while let Some(p) = cur {
                if p >= n || guard > n {
                    break;
                }
                d += 1;
                cur = parents[p];
                guard += 1;
            }
            depth[i] = d;
        }
        let mut topo_order: Vec<usize> = (0..n).collect();
        topo_order.sort_by_key(|&i| (depth[i], i));

        // Gather direct children per joint so we can determine each `SEC_*` bone's lever axis.
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, &p) in parents.iter().enumerate() {
            if let Some(pi) = p {
                if pi < n {
                    children[pi].push(i);
                }
            }
        }

        let mut sec_joints = Vec::new();
        let mut sec_slot = vec![None; n];
        for &j in &topo_order {
            if !is_secondary_bone(&joint_names[j]) {
                continue;
            }
            let w_j = bind_world_yup[j];
            let rot_j = Mat3::from_mat4(w_j);
            let rot_j_inv = if rot_j.determinant().abs() > 1e-6 {
                rot_j.inverse()
            } else {
                Mat3::IDENTITY
            };
            let pos_j = w_j.w_axis.truncate();

            // Prefer average vector toward direct children; otherwise fall back
            // to offset from parent, or local -Y (gravity hang axis).
            let mut dir_world = Vec3::ZERO;
            if !children[j].is_empty() {
                for &c in &children[j] {
                    dir_world += bind_world_yup[c].w_axis.truncate() - pos_j;
                }
                dir_world /= children[j].len() as f32;
            } else if let Some(pi) = parents[j] {
                if pi < n {
                    dir_world = pos_j - bind_world_yup[pi].w_axis.truncate();
                }
            }
            let mut dir_local = rot_j_inv * dir_world;
            let raw_len = dir_local.length();
            let lever_len = if raw_len.is_finite() && raw_len > 1e-3 {
                raw_len.clamp(0.03, 0.22)
            } else {
                0.08
            };
            if raw_len > 1e-4 && dir_local.is_finite() {
                dir_local /= raw_len;
            } else {
                dir_local = Vec3::NEG_Y;
            }

            let slot = sec_joints.len();
            sec_slot[j] = Some(slot);
            sec_joints.push(SecondaryJointState {
                joint_idx: j,
                rest_dir_local: dir_local,
                lever_len,
                rot_offset: Vec3::ZERO,
                ang_vel: Vec3::ZERO,
                prev_world_pos: None,
                prev_world_vel: Vec3::ZERO,
            });
        }

        if sec_joints.is_empty() {
            return None;
        }

        Some(Self {
            config,
            joints: sec_joints,
            sec_slot,
            topo_order,
            parents: parents.to_vec(),
        })
    }

    /// Number of discovered `SEC_*` secondary bones.
    pub fn bone_count(&self) -> usize {
        self.joints.len()
    }

    /// Skeleton joint indices managed by this solver.
    pub fn joint_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.joints.iter().map(|s| s.joint_idx)
    }

    pub fn config(&self) -> &SecondaryBoneConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut SecondaryBoneConfig {
        &mut self.config
    }

    /// Current deflection magnitude (degrees) of each managed `SEC_*` joint.
    pub fn current_angles_deg(&self) -> Vec<(usize, f32)> {
        self.joints
            .iter()
            .map(|s| (s.joint_idx, s.rot_offset.length().to_degrees()))
            .collect()
    }

    /// Zero all angular offsets and velocities (call on clip switch, seek, or toggle off).
    pub fn reset(&mut self) {
        for s in &mut self.joints {
            s.rot_offset = Vec3::ZERO;
            s.ang_vel = Vec3::ZERO;
            s.prev_world_pos = None;
            s.prev_world_vel = Vec3::ZERO;
        }
    }

    /// Advance all `SEC_*` springs by `frame_dt` seconds and write updated
    /// `out_world_yup` and `out_skin_yup` matrices (`out_skin_yup[j] = out_world_yup[j] * inv_bind_yup[j]`).
    ///
    /// Returns `true` if any `SEC_*` joint has a non-negligible spring deflection.
    pub fn step(
        &mut self,
        frame_dt: f32,
        animated_world_yup: &[Mat4],
        inv_bind_yup: &[Mat4],
        out_world_yup: &mut [Mat4],
        out_skin_yup: &mut [Mat4],
    ) -> bool {
        let n = self.parents.len();
        if animated_world_yup.len() < n || inv_bind_yup.len() < n || out_world_yup.len() < n || out_skin_yup.len() < n {
            return false;
        }
        out_world_yup[..n].copy_from_slice(&animated_world_yup[..n]);
        if !frame_dt.is_finite() || frame_dt <= 0.0 {
            for j in 0..n {
                out_skin_yup[j] = out_world_yup[j] * inv_bind_yup[j];
            }
            return false;
        }

        let dt_total = frame_dt.clamp(1.0 / 240.0, 1.0 / 30.0);
        let substeps = ((dt_total * 120.0).ceil() as usize).clamp(1, 4);
        let dt = dt_total / substeps as f32;

        let stiffness = self.config.stiffness.clamp(1.0, 2000.0);
        let zeta = self.config.damping_ratio.clamp(0.1, 3.0);
        let damping_c = 2.0 * zeta * stiffness.sqrt();
        let inertia = self.config.inertia_scale.clamp(0.0, 4.0);
        let grav_world = Vec3::new(0.0, -9.8 * self.config.gravity_sag.clamp(0.0, 1.0), 0.0);
        let max_rad = self.config.max_angle_deg.clamp(0.0, MAX_SECONDARY_ANGLE_DEG).to_radians();

        // Track modified joints so both `SEC_*` chains and any non-`SEC_*`
        // descendants follow cleanly.
        let mut modified = vec![false; n];
        let mut any_active = false;

        for &j in &self.topo_order {
            let parent_mod = self.parents[j].is_some_and(|p| p < n && modified[p]);
            let base_world = if parent_mod {
                let p = self.parents[j].unwrap();
                let anim_p_inv = if animated_world_yup[p].determinant().abs() > 1e-8 {
                    animated_world_yup[p].inverse()
                } else {
                    Mat4::IDENTITY
                };
                let local = anim_p_inv * animated_world_yup[j];
                out_world_yup[p] * local
            } else {
                animated_world_yup[j]
            };

            if let Some(slot) = self.sec_slot[j] {
                let s = &mut self.joints[slot];
                let pos_cur = base_world.w_axis.truncate();
                let a_world = if !pos_cur.is_finite() {
                    s.rot_offset = Vec3::ZERO;
                    s.ang_vel = Vec3::ZERO;
                    s.prev_world_pos = None;
                    s.prev_world_vel = Vec3::ZERO;
                    Vec3::ZERO
                } else if let Some(prev_pos) = s.prev_world_pos {
                    let jump = pos_cur - prev_pos;
                    if jump.length_squared() > 0.35 * 0.35 {
                        // Teleport / seek guard.
                        s.rot_offset = Vec3::ZERO;
                        s.ang_vel = Vec3::ZERO;
                        s.prev_world_vel = Vec3::ZERO;
                        s.prev_world_pos = Some(pos_cur);
                        Vec3::ZERO
                    } else {
                        let v_cur = jump / dt_total;
                        let a = ((v_cur - s.prev_world_vel) / dt_total).clamp_length_max(40.0);
                        s.prev_world_pos = Some(pos_cur);
                        s.prev_world_vel = v_cur.clamp_length_max(15.0);
                        a
                    }
                } else {
                    s.prev_world_pos = Some(pos_cur);
                    s.prev_world_vel = Vec3::ZERO;
                    Vec3::ZERO
                };

                let rot_world = orthonormal_mat3(Mat3::from_mat4(base_world));
                let f_world = -a_world * inertia + grav_world;
                let f_local = rot_world.transpose() * f_world;
                // Swing torque perpendicular to `rest_dir_local` (no axial twist).
                let torque = s.rest_dir_local.cross(f_local) / s.lever_len;

                for _ in 0..substeps {
                    let ang_acc = torque - stiffness * s.rot_offset - damping_c * s.ang_vel;
                    s.ang_vel = (s.ang_vel + ang_acc * dt).clamp_length_max(15.0);
                    // Project out twist along bone lever axis.
                    s.ang_vel -= s.rest_dir_local * s.ang_vel.dot(s.rest_dir_local);
                    s.rot_offset += s.ang_vel * dt;
                    s.rot_offset -= s.rest_dir_local * s.rot_offset.dot(s.rest_dir_local);

                    if !s.rot_offset.is_finite() || !s.ang_vel.is_finite() {
                        s.rot_offset = Vec3::ZERO;
                        s.ang_vel = Vec3::ZERO;
                        break;
                    }
                    let ang = s.rot_offset.length();
                    if ang > max_rad && ang > 1e-6 {
                        let dir = s.rot_offset / ang;
                        s.rot_offset = dir * max_rad;
                        let outward = s.ang_vel.dot(dir);
                        if outward > 0.0 {
                            s.ang_vel -= dir * outward;
                        }
                    }
                }

                let ang = s.rot_offset.length();
                if ang > 1e-5 {
                    any_active = true;
                }
                let dq = if ang > 1e-6 {
                    Quat::from_scaled_axis(s.rot_offset)
                } else {
                    Quat::IDENTITY
                };
                let w_out = base_world * Mat4::from_quat(dq);
                out_world_yup[j] = w_out;
                modified[j] = true;
            } else if parent_mod {
                out_world_yup[j] = base_world;
                modified[j] = true;
            }
        }

        for j in 0..n {
            out_skin_yup[j] = out_world_yup[j] * inv_bind_yup[j];
        }
        any_active
    }

    /// Convenience wrapper when caller only needs the updated `out_skin_yup` slice.
    pub fn step_skin_only(
        &mut self,
        frame_dt: f32,
        animated_world_yup: &[Mat4],
        inv_bind_yup: &[Mat4],
        out_skin_yup: &mut [Mat4],
    ) -> bool {
        let mut world_tmp = vec![Mat4::IDENTITY; self.parents.len()];
        self.step(frame_dt, animated_world_yup, inv_bind_yup, &mut world_tmp, out_skin_yup)
    }
}

// ---------------------------------------------------------------------------
// Internal math & hash helpers
// ---------------------------------------------------------------------------

#[inline]
fn mat4_is_finite(m: &Mat4) -> bool {
    m.x_axis.is_finite() && m.y_axis.is_finite() && m.z_axis.is_finite() && m.w_axis.is_finite()
}

#[inline]
fn orthonormal_mat3(m: Mat3) -> Mat3 {
    let x = m.x_axis.normalize_or_zero();
    let y = (m.y_axis - x * m.y_axis.dot(x)).normalize_or_zero();
    let z = x.cross(y).normalize_or_zero();
    if x.length_squared() < 0.5 || y.length_squared() < 0.5 || z.length_squared() < 0.5 {
        Mat3::IDENTITY
    } else {
        Mat3::from_cols(x, y, z)
    }
}

fn hash_mats(mats: &[Mat4]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for m in mats {
        for x in m.to_cols_array() {
            let q = (x * 10_000.0).round() as i32 as u32 as u64;
            h = (h ^ q).wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

fn hash_vec3(v: Vec3) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for x in v.to_array() {
        let q = (x * 10_000.0).round() as i32 as u32 as u64;
        h = (h ^ q).wrapping_mul(0x100_0000_01b3);
    }
    h
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloth::{Edge, VertexChannel};
    use crate::groom::{Cuboid, Taper};

    /// Build a synthetic `nx x ny` hanging cloth grid in the XZ plane (`y = 0`),
    /// pinned along the top row (`iy == 0`) with linearly increasing pin weight downward.
    fn make_cloth_grid(nx: usize, ny: usize, spacing: f32, bone_name: Option<&str>) -> Set {
        let mut particles = Vec::with_capacity(nx * ny);
        let mut pin_vals = Vec::with_capacity(nx * ny);
        for iy in 0..ny {
            for ix in 0..nx {
                let x = ix as f32 * spacing;
                let z = 1.0 - iy as f32 * spacing;
                let im = if iy == 0 { 0.0 } else { 10.0 };
                particles.push([x, 0.0, z, im]);
                let w = if iy == 0 {
                    0u8
                } else {
                    ((iy as f32 / (ny - 1).max(1) as f32) * 255.0).round() as u8
                };
                pin_vals.push(w);
            }
        }
        let idx = |ix: usize, iy: usize| (iy * nx + ix) as u16;
        let mut edges = Vec::new();
        let mut n_stretch = 0u16;
        let mut n_shear = 0u16;
        let mut n_bend = 0u32;

        // Stretch edges (horizontal + vertical)
        for iy in 0..ny {
            for ix in 0..nx {
                if ix + 1 < nx {
                    edges.push(Edge { a: idx(ix, iy), b: idx(ix + 1, iy), rest: spacing, k: 1.0, flags: 0 });
                    n_stretch += 1;
                }
                if iy + 1 < ny {
                    edges.push(Edge { a: idx(ix, iy), b: idx(ix, iy + 1), rest: spacing, k: 1.0, flags: 0 });
                    n_stretch += 1;
                }
            }
        }
        // Inject a SIMD-8 padding dummy lane to verify padding filtering.
        edges.push(Edge { a: 0, b: 0, rest: 0.0, k: 0.0, flags: 0 });
        // Shear diagonals
        let diag = spacing * std::f32::consts::SQRT_2;
        let mut quads = Vec::new();
        for iy in 0..ny - 1 {
            for ix in 0..nx - 1 {
                let (a, b, c, d) = (idx(ix, iy), idx(ix + 1, iy), idx(ix + 1, iy + 1), idx(ix, iy + 1));
                quads.push([a, b, c, d]);
                edges.push(Edge { a, b: c, rest: diag, k: 1.0, flags: 0 });
                edges.push(Edge { a: b, b: d, rest: diag, k: 1.0, flags: 0 });
                n_shear += 2;
            }
        }
        // Bend edges (2-hop)
        for iy in 0..ny {
            for ix in 0..nx {
                if ix + 2 < nx {
                    edges.push(Edge { a: idx(ix, iy), b: idx(ix + 2, iy), rest: 2.0 * spacing, k: 1.0, flags: 0 });
                    n_bend += 1;
                }
                if iy + 2 < ny {
                    edges.push(Edge { a: idx(ix, iy), b: idx(ix, iy + 2), rest: 2.0 * spacing, k: 1.0, flags: 0 });
                    n_bend += 1;
                }
            }
        }

        let bindings = if let Some(bname) = bone_name {
            let bh = crate::meta7a::joaat(bname);
            vec![
                ParticleSkin {
                    bones: [bh, 0, 0, 0, 0, 0, 0, 0],
                    weights: [255, 0, 0, 0, 0, 0, 0, 0],
                };
                nx * ny
            ]
        } else {
            Vec::new()
        };

        Set {
            particles,
            edges,
            guid: 0,
            total_mass_kg: 0.25,
            n_stretch,
            n_shear,
            n_bend,
            quads,
            frame_quats: Vec::new(),
            voronoi_areas: Vec::new(),
            garment_bindings: bindings,
            body_bindings: Vec::new(),
            channels: vec![VertexChannel {
                hash: cloth::CHANNEL_DEFAULT,
                name: Some("default".into()),
                values: pin_vals,
            }],
            selections: Vec::new(),
        }
    }

    #[test]
    fn cloth_sim_pins_rest_lengths_and_tether_clamp() {
        let set = make_cloth_grid(5, 5, 0.05, Some("SKEL_Root"));
        let joints = vec!["SKEL_Root".to_string()];
        let cfg = ClothSimConfig {
            max_pin_radius_m: 0.08,
            ..Default::default()
        };
        let mut sim = ClothSim::new(&set, &joints, cfg);
        let skin = [Mat4::from_translation(Vec3::new(0.2, 0.0, 0.0))];
        sim.reset(&skin);

        // Apply strong wind + gravity for 60 frames.
        for _ in 0..60 {
            sim.step(1.0 / 60.0, &skin, Vec3::new(0.0, 8.0, 0.0), None);
        }

        // Top row (pinned) must stay locked to kinematic target.
        for ix in 0..5 {
            let err = sim.positions_rage()[ix].distance(sim.kinematic_rage()[ix]);
            assert!(err < 1e-6, "pinned vertex {ix} drifted by {err}");
        }

        // Bottom row must move under wind, remain finite, and obey pin-radius tether clamp.
        let mut bottom_disp = 0.0f32;
        for i in 0..sim.particle_count() {
            let p = sim.positions_rage()[i];
            let k = sim.kinematic_rage()[i];
            assert!(p.is_finite(), "non-finite particle {i}");
            let r = sim.pin_radii()[i];
            let d = p.distance(k);
            assert!(d <= r + 1e-4, "particle {i} exceeded pin tether {d} > {r}");
            if i >= 20 {
                bottom_disp = bottom_disp.max(d);
            }
        }
        assert!(bottom_disp > 0.01, "free bottom hem should deflect under wind (got {bottom_disp})");

        // Stretch edges should stay within 15% of rest length under strong load.
        for e in &sim.edges {
            if e.kind == EdgeKind::Stretch {
                let len = sim.positions_rage()[e.a as usize].distance(sim.positions_rage()[e.b as usize]);
                assert!(
                    (len - e.rest).abs() <= e.rest * 0.15 + 1e-3,
                    "stretch edge length {len} vs rest {}",
                    e.rest
                );
            }
        }

        // Reset snaps cleanly back to kinematic pose.
        sim.reset(&skin);
        for i in 0..sim.particle_count() {
            assert!(sim.positions_rage()[i].distance(sim.kinematic_rage()[i]) < 1e-6);
        }
    }

    #[test]
    fn cloth_sim_collider_push_out_and_nan_resilience() {
        let set = make_cloth_grid(5, 5, 0.05, Some("SKEL_Root"));
        let joints = vec!["SKEL_Root".to_string()];
        let mut sim = ClothSim::new(&set, &joints, ClothSimConfig::default());
        let skin = [Mat4::IDENTITY];
        sim.reset(&skin);

        // Place a sphere/capsule and box collider right in the cloth's windward path (+Y).
        let col = Colliders::shapes(vec![Taper {
            a: [0.10, 0.05, 0.85],
            b: [0.10, 0.05, 0.90],
            ra: 0.045,
            rb: 0.045,
        }])
        .with_boxes(vec![Cuboid {
            centre: [0.20, 0.06, 0.85],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            half: [0.03, 0.03, 0.05],
        }]);

        for _ in 0..45 {
            sim.step(1.0 / 60.0, &skin, Vec3::new(0.0, 6.0, 0.0), Some(&col));
        }
        // Every free particle must remain outside collider surfaces (within tiny tolerance).
        for i in 5..sim.particle_count() {
            let sd = col.dist(sim.positions_rage()[i].to_array());
            assert!(sd >= -0.002, "particle {i} penetrated collider (sd={sd})");
        }

        // Extreme / NaN inputs must never produce NaNs or explosions.
        assert!(!sim.step(f32::NAN, &skin, Vec3::splat(f32::INFINITY), Some(&col)));
        assert!(!sim.step(-0.1, &skin, Vec3::ZERO, Some(&col)));
        sim.step(5.0, &[Mat4::from_cols_array(&[f32::NAN; 16])], Vec3::splat(f32::NAN), Some(&col));
        for p in sim.positions_rage() {
            assert!(p.is_finite());
        }
    }

    #[test]
    fn cloth_cage_bind_exact_identity_falloff_and_bind_space_roundtrip() {
        let set = make_cloth_grid(4, 4, 0.05, Some("SKEL_Root"));
        let joints_names = vec!["SKEL_Root".to_string()];
        let mut sim = ClothSim::new(&set, &joints_names, ClothSimConfig::default());

        // Render mesh with 4 verts right over the free cloth patch (+1 cm normal offset)
        // plus 1 rigid vertex far away (0.5 m away -> alpha == 0).
        let mesh_rage = vec![
            [0.05, 0.01, 0.90],
            [0.10, 0.01, 0.90],
            [0.10, 0.01, 0.85],
            [0.05, 0.01, 0.85],
            [0.05, 0.50, 0.90], // far from cloth patch -> unbound
        ];
        let mesh_yup: Vec<[f32; 3]> = mesh_rage.iter().copied().map(rage_to_yup).collect();
        let mesh_nrm_yup = vec![[0.0, 0.0, -1.0]; 5];
        let indices = vec![0u32, 1, 2, 0, 2, 3];

        let bind = ClothCageBind::bind_yup(&mesh_yup, &sim, 0.05);
        assert_eq!(bind.bound_count(), 4);
        assert!(bind.vertex_alpha(4) == 0.0);

        // 1. Exact bind-pose identity when sim == kin.
        sim.reset(&[Mat4::IDENTITY]);
        let (mut out_pos, mut out_nrm) = (Vec::new(), Vec::new());
        bind.deform_world_rage(
            sim.positions_rage(),
            sim.kinematic_rage(),
            &mesh_rage,
            &indices,
            &mut out_pos,
            &mut out_nrm,
        );
        for (a, b) in out_pos.iter().zip(&mesh_rage) {
            let err = Vec3::from_array(*a).distance(Vec3::from_array(*b));
            assert!(err < 1e-6, "bind-pose identity violated: {err}");
        }
        for n in &out_nrm {
            let len = Vec3::from_array(*n).length();
            assert!((len - 1.0).abs() < 1e-4 && len.is_finite());
        }

        // 2. Step cloth under wind + animated root rotation and test bind-space GPU round-trip.
        let root_yup = Mat4::from_translation(Vec3::new(0.1, 0.05, -0.2)) * Mat4::from_rotation_y(0.45);
        let skin_yup = [root_yup];
        let skin_rage = crate::hairsim::yup_skins_to_rage(&skin_yup);
        sim.reset(&skin_rage);
        for _ in 0..30 {
            sim.step(1.0 / 60.0, &skin_rage, Vec3::new(0.0, 5.0, 0.0), None);
        }

        let skinned_yup: Vec<[f32; 3]> = mesh_yup
            .iter()
            .map(|&p| root_yup.transform_point3(Vec3::from_array(p)).to_array())
            .collect();
        let (mut world_pos, mut world_nrm) = (Vec::new(), Vec::new());
        bind.deform_world_yup(
            sim.positions_rage(),
            sim.kinematic_rage(),
            &skinned_yup,
            &indices,
            &mut world_pos,
            &mut world_nrm,
        );
        // Bound vertices moved; far vertex (index 4) stayed exact.
        let bound_move = Vec3::from_array(world_pos[2]).distance(Vec3::from_array(skinned_yup[2]));
        let far_move = Vec3::from_array(world_pos[4]).distance(Vec3::from_array(skinned_yup[4]));
        assert!(bound_move > 0.005, "bound mesh vertex should follow cloth (moved {bound_move})");
        assert!(far_move < 1e-6, "unbound vertex must follow standard skinning (moved {far_move})");

        // GPU bind-space round-trip: `root_yup * out_bind_pos == world_pos`.
        let v_joints = vec![[0u16, 0, 0, 0]; 5];
        let v_weights = vec![[1.0f32, 0.0, 0.0, 0.0]; 5];
        let (mut bind_pos_out, mut bind_nrm_out) = (Vec::new(), Vec::new());
        bind.deform_bind_yup(
            sim.positions_rage(),
            sim.kinematic_rage(),
            &mesh_yup,
            &mesh_nrm_yup,
            &v_joints,
            &v_weights,
            &indices,
            &skin_yup,
            &mut bind_pos_out,
            &mut bind_nrm_out,
        );
        for i in 0..5 {
            let gpu_pos = root_yup.transform_point3(Vec3::from_array(bind_pos_out[i]));
            let err = gpu_pos.distance(Vec3::from_array(world_pos[i]));
            assert!(err < 1e-4, "GPU bind-space round-trip mismatch at v{i}: {err}");
            let nl = Vec3::from_array(bind_nrm_out[i]).length();
            assert!((nl - 1.0).abs() < 1e-3 && nl.is_finite());
        }
    }

    #[test]
    fn secondary_bone_sim_prefix_matching_clamp_damping_and_reset() {
        let names = vec![
            "SKEL_Root".to_string(),
            "MH_Helper".to_string(),
            "SEC_Chain_A".to_string(),
            "SEC_Chain_B".to_string(),
            "GM_Sleeve".to_string(),
        ];
        let parents = vec![None, Some(0), Some(0), Some(2), Some(0)];
        let bind_world = vec![
            Mat4::IDENTITY,
            Mat4::from_translation(Vec3::new(0.1, 1.0, 0.0)),
            Mat4::from_translation(Vec3::new(0.0, 1.2, 0.1)),
            Mat4::from_translation(Vec3::new(0.0, 1.12, 0.1)),
            Mat4::from_translation(Vec3::new(-0.2, 1.1, 0.0)),
        ];
        let inv_bind: Vec<Mat4> = bind_world.iter().map(|m| m.inverse()).collect();

        // Request 60° in config -> solver must still enforce hard <= 25° clamp.
        let cfg = SecondaryBoneConfig {
            max_angle_deg: 60.0,
            gravity_sag: 0.0,
            ..Default::default()
        };
        let mut sim = SecondaryBoneSim::new(&names, &parents, &bind_world, cfg).expect("SEC_* bones exist");
        assert_eq!(sim.bone_count(), 2);
        let idxs: Vec<usize> = sim.joint_indices().collect();
        assert_eq!(idxs, vec![2, 3]);

        // Skeleton without `SEC_*` bones returns `None`.
        assert!(SecondaryBoneSim::new(
            &["SKEL_Root".into(), "RB_Spine".into()],
            &[None, Some(0)],
            &[Mat4::IDENTITY, Mat4::IDENTITY],
            SecondaryBoneConfig::default(),
        )
        .is_none());

        let mut out_world = vec![Mat4::IDENTITY; names.len()];
        let mut out_skin = vec![Mat4::IDENTITY; names.len()];

        // Violent oscillatory motion to trigger maximum deflection.
        let mut max_seen_deg = 0.0f32;
        for f in 0..80 {
            let x = (f as f32 * 0.45).sin() * 0.18;
            let shift = Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
            let anim: Vec<Mat4> = bind_world.iter().map(|&m| shift * m).collect();
            sim.step(1.0 / 60.0, &anim, &inv_bind, &mut out_world, &mut out_skin);
            for &(_, deg) in &sim.current_angles_deg() {
                assert!(deg.is_finite());
                assert!(deg <= MAX_SECONDARY_ANGLE_DEG + 1e-3, "SEC_* deflection {deg} exceeded 25 deg");
                max_seen_deg = max_seen_deg.max(deg);
            }
            // Non-SEC bones remain untouched.
            assert!(out_world[0].abs_diff_eq(anim[0], 1e-6));
            assert!(out_world[1].abs_diff_eq(anim[1], 1e-6));
            assert!(out_world[4].abs_diff_eq(anim[4], 1e-6));
        }
        assert!(max_seen_deg > 1.0, "SEC_* bones should visibly deflect under acceleration ({max_seen_deg})");

        // Hold still -> critically damped spring settles back near 0°.
        for _ in 0..180 {
            sim.step(1.0 / 60.0, &bind_world, &inv_bind, &mut out_world, &mut out_skin);
        }
        for &(ji, deg) in &sim.current_angles_deg() {
            assert!(deg < 0.25, "SEC_* joint {ji} failed to settle (deg={deg})");
        }

        // Reset restores exact animated identity matrices.
        sim.reset();
        sim.step(0.0, &bind_world, &inv_bind, &mut out_world, &mut out_skin);
        for j in 0..names.len() {
            assert!(out_skin[j].abs_diff_eq(Mat4::IDENTITY, 1e-6));
        }
    }

    #[test]
    fn cloth_sim_body_binding_fallback_and_rest_depth_clearance() {
        let mut set = make_cloth_grid(3, 3, 0.05, None);
        let bh = crate::meta7a::joaat("RB_Pelvis");
        set.body_bindings = vec![
            ParticleSkin {
                bones: [bh, 0, 0, 0, 0, 0, 0, 0],
                weights: [255, 0, 0, 0, 0, 0, 0, 0],
            };
            set.particles.len()
        ];
        let joints = vec!["RB_Pelvis".to_string()];
        let mut sim = ClothSim::new(&set, &joints, ClothSimConfig::default());

        // Collider enclosing the rest cloth slightly (-0.01 m inside): set_rest_colliders
        // should prevent an outward pop on frame 1 when gravity/wind are zero.
        let col = Colliders::shapes(vec![Taper {
            a: [0.05, 0.0, 0.95],
            b: [0.05, 0.0, 0.90],
            ra: 0.06,
            rb: 0.06,
        }]);
        sim.set_rest_colliders(&col);
        sim.config_mut().gravity_z = 0.0;
        let skin = [Mat4::from_translation(Vec3::new(0.0, 0.25, 0.0))];
        sim.reset(&skin);
        assert!((sim.kinematic_rage()[0].y - 0.25).abs() < 1e-5, "body_bindings fallback must drive kinematic targets");
        sim.step(1.0 / 60.0, &skin, Vec3::ZERO, Some(&col));
        for i in 0..sim.particle_count() {
            assert!(sim.positions_rage()[i].is_finite());
        }
    }

    /// Live smoke test against decoded retail `phVerletCloth` resources when
    /// `SIXNG_GAME_DIR` is set (zero hardcoded asset names or paths).
    #[test]
    #[ignore]
    fn live_retail_cloth_sim_smoke() {
        let Ok(game_dir) = std::env::var("SIXNG_GAME_DIR") else {
            return;
        };
        let archives = crate::game::discover(std::path::Path::new(&game_dir));
        let Some(info) = crate::game::resolve(&archives, "packs") else {
            return;
        };
        let entries = if let Ok(work_dir) = std::env::var("SIXNG_WORK_DIR") {
            let ix_path = crate::scan::index_path(&std::path::Path::new(&work_dir).join("index"), &info.id);
            crate::scan::load_index(&ix_path).expect("load read-only packs index").entries
        } else {
            crate::scan::scan_entries_in_memory(&info.path, &info.id).expect("scan packs.rpf")
        };
        let empty = HashMap::new();
        let mut tested = 0usize;

        for e in entries.iter().filter(|e| e.name.is_none() && e.kind == crate::classify::Kind::RageObj) {
            if tested >= 5 {
                break;
            }
            let Ok(r) = crate::resource::Resource::load_sys(&info.path, e) else { continue };
            if !cloth::is_cloth(&r.sys) {
                continue;
            }
            let Ok(parsed) = cloth::parse(&r, &empty) else { continue };
            if !parsed.soft {
                continue;
            }
            let Some(set) = parsed.sets.first() else { continue };
            if set.particles.len() < 16 || set.quads.is_empty() || set.real_edge_count() < 16 {
                continue;
            }

            let mut sim = ClothSim::new(set, &[], ClothSimConfig::default());
            let rest_pts: Vec<[f32; 3]> = sim.rest_positions_rage().iter().map(|v| v.to_array()).collect();
            let tris = sim.triangles().to_vec();
            let mut rest_nrms = Vec::new();
            compute_smooth_normals_into(&rest_pts, &tris, [0.0, 0.0, 1.0], &mut rest_nrms);

            // Synthesize a garment surface mesh offset +4 mm along cloth normals.
            let mesh_rage: Vec<[f32; 3]> = rest_pts
                .iter()
                .zip(&rest_nrms)
                .map(|(p, n)| [p[0] + n[0] * 0.004, p[1] + n[1] * 0.004, p[2] + n[2] * 0.004])
                .collect();
            let cage = ClothCageBind::bind(&mesh_rage, &rest_pts, &tris, sim.pin_radii(), 0.05);

            // Exact rest-pose cage identity check.
            sim.reset(&[]);
            let (mut out_p, mut out_n) = (Vec::new(), Vec::new());
            cage.deform_world_rage(sim.positions_rage(), sim.kinematic_rage(), &mesh_rage, &tris, &mut out_p, &mut out_n);
            for (a, b) in out_p.iter().zip(&mesh_rage) {
                let err = Vec3::from_array(*a).distance(Vec3::from_array(*b));
                assert!(err < 1e-5, "rest cage identity error {err}");
            }

            // Place a synthetic torso capsule collider near the cloth centroid.
            let ctr = sim.rest_positions_rage().iter().copied().sum::<Vec3>() / sim.particle_count() as f32;
            let col = Colliders::shapes(vec![Taper {
                a: [ctr.x, ctr.y - 0.12, ctr.z + 0.15],
                b: [ctr.x, ctr.y - 0.12, ctr.z - 0.15],
                ra: 0.09,
                rb: 0.09,
            }]);
            sim.set_rest_colliders(&col);

            // Step 120 frames under gravity + wind + collider.
            for _ in 0..120 {
                sim.step(1.0 / 60.0, &[], Vec3::new(1.5, 2.5, 0.0), Some(&col));
            }
            let mut max_disp = 0.0f32;
            for i in 0..sim.particle_count() {
                let p = sim.positions_rage()[i];
                let k = sim.kinematic_rage()[i];
                assert!(p.is_finite(), "NaN/Inf in live cloth particle {i}");
                let d = p.distance(k);
                let r = sim.pin_radii()[i];
                if sim.inv_masses()[i] <= 0.0 {
                    assert!(d < 1e-5, "pinned particle {i} moved by {d}");
                } else {
                    assert!(d <= r + 1e-3, "particle {i} exceeded pin tether {d} > {r}");
                    assert!(d <= sim.config().max_displacement_m + 1e-3);
                    max_disp = max_disp.max(d);
                }
            }

            cage.deform_world_rage(sim.positions_rage(), sim.kinematic_rage(), &mesh_rage, &tris, &mut out_p, &mut out_n);
            for (p, n) in out_p.iter().zip(&out_n) {
                assert!(Vec3::from_array(*p).is_finite());
                let nl = Vec3::from_array(*n).length();
                assert!((nl - 1.0).abs() < 1e-3 && nl.is_finite());
            }

            eprintln!(
                "live_retail_cloth_sim_smoke #{}: particles={} edges={} quads={} bound_verts={} max_disp_m={:.4}",
                tested + 1,
                sim.particle_count(),
                sim.edge_count(),
                sim.quads().len(),
                cage.bound_count(),
                max_disp
            );
            tested += 1;
        }
        assert!(tested >= 3, "expected at least 3 decoded retail phVerletCloth sets, found {tested}");
    }
}
