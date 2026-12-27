//! Real-time guide-strand hair & fur XPBD/Verlet physics simulator.
//!
//! Steps guide strands each frame using the game's `smh_sim_1` constraint
//! equations (`groom::SimData`: softness compliance `c`, bend compliance,
//! rest lengths, velocity damping `sys+0xF6`, velocity clamping `sys+0xF4`,
//! leash `B3`/`leash_e`), modulated by the retail `rage__crsmHairContextSetupDatabase`
//! parameters (`LinearDensity`, `CollisionFriction`, `SimulationThickness`,
//! `FtlDamping`, `VelocityDamping`, `VelocityClamping`, `HalfAirDragCoeff`,
//! `AirOcclusionStrength`, `AirTurbulenceScale`, `MaxSoftnessCompliance`),
//! live bone-skinned guide targets (human `SKEL_Head` or animal `A4`/`A5`
//! multi-bone skinning), live bone-attached `fragphys` capsule & box colliders,
//! hat crown containment, and turbulent aerodynamic wind.

use crate::groom::{Coat, Colliders, Crown, Cuboid, Groom, SimData, Taper};
use crate::hairexport::BoneBoundPiece;
use crate::hairtables::{HairBoundModifier, HairContextSetup};
use glam::{Mat3, Mat4, Vec3};
use rayon::prelude::*;

/// Runtime hair physics context matching the 6 ordered slots in
/// `rage__crsmHairContextSetupPresetDatabase` plus the neutral `Dry` baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HairContextKind {
    #[default]
    Dry,
    Wet,
    Windy,
    Messy,
    UnderWater,
    UpsideDown,
}

impl HairContextKind {
    pub const ALL: [HairContextKind; 6] = [
        HairContextKind::Dry,
        HairContextKind::Wet,
        HairContextKind::Windy,
        HairContextKind::Messy,
        HairContextKind::UnderWater,
        HairContextKind::UpsideDown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dry => "Dry (default)",
            Self::Wet => "Wet",
            Self::Windy => "Windy",
            Self::Messy => "Messy",
            Self::UnderWater => "Underwater",
            Self::UpsideDown => "Upside-down",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dry" | "normal" | "default" => Some(Self::Dry),
            "wet" => Some(Self::Wet),
            "wind" | "windy" => Some(Self::Windy),
            "messy" => Some(Self::Messy),
            "underwater" | "water" => Some(Self::UnderWater),
            "upside-down" | "upsidedown" | "inverted" => Some(Self::UpsideDown),
            _ => None,
        }
    }

    /// Ordered slot index inside `HairContextSetupPresetDatabase::contexts`
    /// (`[0] Wet, [1] UnderWater, [2] Messy, [3] UpsideDown, [4] Worn, [5] Wind`),
    /// or `None` for the neutral `Dry` baseline.
    pub fn preset_slot(self) -> Option<usize> {
        match self {
            Self::Dry => None,
            Self::Wet => Some(0),
            Self::UnderWater => Some(1),
            Self::Messy => Some(2),
            Self::UpsideDown => Some(3),
            Self::Windy => Some(5),
        }
    }

    /// Key name in `rage__crsmHairContextSetupDatabase` for human hair vs animal fur.
    pub fn setup_key(self, animal: bool) -> &'static str {
        match (self, animal) {
            (Self::Dry, _) => "Default_NoChange",
            (Self::Wet, false) => "Default_Wet_Standard",
            (Self::Wet, true) => "Fur_Default_Wet_Standard",
            (Self::Windy, false) => "Default_Wind_Standard",
            (Self::Windy, true) => "Fur_Default_Wind_Standard",
            (Self::Messy, false) => "Default_Messy_Standard",
            (Self::Messy, true) => "Fur_Default_Messy_Standard",
            (Self::UnderWater, false) => "Default_UnderWater_Standard",
            (Self::UnderWater, true) => "Fur_Default_UnderWater_Standard",
            (Self::UpsideDown, false) => "Default_UpsideDown_Standard",
            (Self::UpsideDown, true) => "Default_UpsideDown_MidLength",
        }
    }

    /// Built-in fallback parameters matching the retail `Default_*_Standard`
    /// records when `hair_tables.json` has not been loaded.
    pub fn default_setup(self) -> HairContextSetup {
        use crate::hairtables::AffineMod as A;
        let mut s = HairContextSetup::default();
        match self {
            Self::Dry => {}
            Self::Wet => {
                s.linear_density = A { mul: 1.5, add: 0.0 };
                s.collision_friction = A { mul: 2.5, add: 0.25 };
                s.simulation_thickness = A { mul: 0.1, add: 0.0 };
                s.ftl_damping = A { mul: 1.05, add: 0.02 };
                s.half_air_drag = A { mul: 0.3, add: 0.0 };
                s.air_turbulence = A { mul: 0.7, add: 0.0 };
                s.max_softness_compliance = A { mul: 1.75, add: 0.0 };
                s.max_local_softness_compliance = A { mul: 1.5, add: 0.0 };
                s.clump_profile_multiplier = [0.2, 0.5];
                s.flyaway_clump_bias = 0.75;
                s.clump_curl_amplitude = A { mul: 0.5, add: 0.0 };
                s.clump_curl_frequency = A { mul: 0.5, add: 0.0 };
                s.clump_frizz_amplitude = A { mul: 0.5, add: 0.0 };
                s.clump_frizz_frequency = A { mul: 0.5, add: 0.0 };
                s.clump_direction_randomness = A { mul: 0.5, add: 0.0 };
                s.flyaway_curl_amplitude = A { mul: 0.5, add: 0.0 };
                s.flyaway_curl_frequency = A { mul: 0.5, add: 0.0 };
                s.flyaway_frizz_amplitude = A { mul: 0.5, add: 0.0 };
                s.flyaway_frizz_frequency = A { mul: 0.5, add: 0.0 };
                s.flyaway_direction_randomness = A { mul: 0.5, add: 0.0 };
            }
            Self::Windy => {
                s.simulation_thickness = A { mul: 1.0, add: 0.005 };
                s.air_occlusion = A { mul: 0.5, add: 0.0 };
                s.max_softness_compliance = A { mul: 2.0, add: 1.5 };
                s.max_local_softness_compliance = A { mul: 2.0, add: 1.5 };
                s.flyaway_clump_bias = -0.5;
            }
            Self::Messy => {
                s.linear_density = A { mul: 0.85, add: 0.0 };
                s.simulation_thickness = A { mul: 1.2, add: 0.0 };
                s.half_air_drag = A { mul: 1.25, add: 0.0 };
                s.air_occlusion = A { mul: 0.5, add: 0.0 };
                s.max_local_softness_compliance = A { mul: 0.85, add: 0.0 };
                s.clump_profile_multiplier = [1.1, 0.5];
                s.flyaway_clump_bias = -0.1;
                s.clump_curl_amplitude = A { mul: 1.01, add: 0.014 };
                s.clump_curl_frequency = A { mul: 1.0, add: 2.5 };
                s.clump_curl_frizz_start = A { mul: 0.75, add: 0.0 };
                s.clump_frizz_amplitude = A { mul: 1.01, add: 0.012 };
                s.clump_frizz_frequency = A { mul: 1.025, add: 3.0 };
                s.clump_direction_randomness = A { mul: 1.0, add: 0.1 };
                s.flyaway_curl_amplitude = A { mul: 1.01, add: 0.005 };
                s.flyaway_curl_frequency = A { mul: 1.01, add: 1.0 };
                s.flyaway_curl_frizz_start = A { mul: 0.75, add: 0.0 };
                s.flyaway_frizz_amplitude = A { mul: 1.01, add: 0.005 };
                s.flyaway_frizz_frequency = A { mul: 1.01, add: 1.0 };
                s.flyaway_direction_randomness = A { mul: 1.0, add: 0.03 };
            }
            Self::UnderWater => {
                s.linear_density = A { mul: 2.0, add: 0.0 };
                s.collision_friction = A { mul: 1.25, add: 0.05 };
                s.simulation_thickness = A { mul: 1.0, add: 0.005 };
                s.ftl_damping = A { mul: 2.5, add: 0.0 };
                s.velocity_damping = A { mul: 1.0, add: 1.1 };
                s.half_air_drag = A { mul: 0.1, add: 0.0 };
                s.air_turbulence = A { mul: 0.1, add: 0.0 };
                s.max_softness_compliance = A { mul: 6.0, add: 0.0 };
                s.max_local_softness_compliance = A { mul: 1.5, add: 0.0 };
                s.clump_profile_multiplier = [0.8, 0.5];
                s.flyaway_clump_bias = -0.5;
                s.clump_direction_randomness = A { mul: 1.1, add: 0.1 };
                s.flyaway_direction_randomness = A { mul: 1.1, add: 0.1 };
            }
            Self::UpsideDown => {
                s.simulation_thickness = A { mul: 1.0, add: 0.01 };
                s.ftl_damping = A { mul: 1.02, add: 0.0 };
                s.max_softness_compliance = A { mul: 3.0, add: 15.0 };
            }
        }
        s
    }
}

/// Interactive physics controls passed to [`HairSim::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HairSimConfig {
    pub context: HairContextKind,
    pub setup: HairContextSetup,
    /// Wind speed in m/s (0 = calm, 4..10 = breeze, 12..25 = strong wind).
    pub wind_speed: f32,
    /// Wind direction azimuth in degrees in RAGE XY plane (0 = +X, 90 = +Y).
    pub wind_yaw_deg: f32,
    /// Turbulence gust intensity scale (default 1.0).
    pub turbulence: f32,
    /// Gravity multiplier (default 1.0).
    pub gravity_scale: f32,
    /// Rotating-frame turntable angular velocity around RAGE +Z (rad/s).
    /// Produces physical centrifugal flare, Coriolis coupling, Euler spin-up/down
    /// whip, and rotational relative air drag when spinning the character/animal.
    pub turntable_yaw_rate: f32,
    /// Pivot point (RAGE Z-up metres) for [`Self::turntable_yaw_rate`].
    pub turntable_pivot: [f32; 3],
}

impl Default for HairSimConfig {
    fn default() -> Self {
        Self {
            context: HairContextKind::Dry,
            setup: HairContextSetup::default(),
            wind_speed: 0.0,
            wind_yaw_deg: 0.0,
            turbulence: 1.0,
            gravity_scale: 1.0,
            turntable_yaw_rate: 0.0,
            turntable_pivot: [0.0; 3],
        }
    }
}

impl HairSimConfig {
    /// Resolve `setup` from cached `hair_tables.json` when available, falling
    /// back to the built-in retail defaults.
    pub fn with_tables(mut self, tables: Option<&serde_json::Value>, animal: bool) -> Self {
        let key = self.context.setup_key(animal);
        self.setup = tables
            .and_then(|v| v.get("context_setups"))
            .and_then(|m| m.get(key))
            .map(HairContextSetup::from_json)
            .unwrap_or_else(|| self.context.default_setup());
        self
    }

    /// Resolve `setup` for a specific groom using its `sys+0xC8`
    /// `HairContextSetupPresetDatabase` hash (`context_preset`) first, falling
    /// back to [`Self::with_tables`] when the groom stores no preset hash or
    /// `hair_tables.json` is unavailable.
    pub fn for_groom(mut self, tables: Option<&serde_json::Value>, context_preset: u32, animal: bool) -> Self {
        if let (Some(t), Some(slot)) = (tables, self.context.preset_slot()) {
            if let Some(setup) = crate::hairtables::resolve_context_setup(t, context_preset, slot) {
                self.setup = setup;
                return self;
            }
        }
        self.with_tables(tables, animal)
    }

    fn wind_vec(&self) -> Vec3 {
        if self.wind_speed.abs() < 1e-4 {
            return Vec3::ZERO;
        }
        let r = self.wind_yaw_deg.to_radians();
        Vec3::new(r.cos() * self.wind_speed, r.sin() * self.wind_speed, 0.0)
    }

    fn gravity_vec(&self) -> Vec3 {
        let base_z = match self.context {
            HairContextKind::UnderWater => 1.2,   // gentle underwater buoyancy
            HairContextKind::UpsideDown => 9.8,   // inverted gravity
            _ => -9.8,
        };
        let density = self.setup.linear_density.apply(1.0).clamp(0.1, 4.0);
        // Heavier wet hair sags more under gravity; buoyant underwater hair stays light.
        let eff_z = if self.context == HairContextKind::UnderWater {
            base_z
        } else {
            base_z * density.sqrt()
        };
        Vec3::new(0.0, 0.0, eff_z * self.gravity_scale)
    }
}

/// Bone-attached capsule & box collider set evaluated live each frame from the
/// character or animal skeleton's skinning matrices.
#[derive(Debug, Clone, Default)]
pub struct LiveBoundRig {
    pub pieces: Vec<BoneBoundPiece>,
}

impl LiveBoundRig {
    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// Build a live RAGE-space [`Colliders`] snapshot for the current frame's
    /// RAGE Z-up skinning matrices (`skin_rage[j] = C^T * skin_yup[j] * C`).
    pub fn evaluate(&self, skin_rage: &[Mat4]) -> Colliders {
        self.evaluate_with_modifier(skin_rage, None)
    }

    /// Like [`Self::evaluate`], applying an optional per-hair-asset
    /// `rage__crsmHairBoundModifierDatabase` scale & translation adjustment.
    pub fn evaluate_with_modifier(&self, skin_rage: &[Mat4], modifier: Option<HairBoundModifier>) -> Colliders {
        let scale = modifier.map_or(1.0, |m| m.scale_modifier.clamp(0.5, 2.0));
        let off = modifier.map_or([0.0; 3], |m| m.translation_offset);
        let mut tapers: Vec<Taper> = Vec::with_capacity(self.pieces.len());
        let mut boxes: Vec<Cuboid> = Vec::new();
        for p in &self.pieces {
            let m = skin_rage.get(p.joint).copied().unwrap_or(Mat4::IDENTITY);
            let (t, b) = p.evaluate(m);
            if let Some(mut t) = t {
                if modifier.is_some() {
                    let mid = [0, 1, 2].map(|c| 0.5 * (t.a[c] + t.b[c]) + off[c]);
                    let half = [0, 1, 2].map(|c| 0.5 * (t.a[c] - t.b[c]) * scale);
                    t.a = [0, 1, 2].map(|c| mid[c] + half[c]);
                    t.b = [0, 1, 2].map(|c| mid[c] - half[c]);
                    t.ra *= scale;
                    t.rb *= scale;
                }
                tapers.push(t);
            }
            if let Some(mut b) = b {
                if modifier.is_some() {
                    for c in 0..3 {
                        b.centre[c] += off[c];
                        b.half[c] *= scale;
                    }
                }
                boxes.push(b);
            }
        }
        Colliders::shapes(tapers).with_boxes(boxes)
    }
}

/// Per-strand guide link & rest-pose style/curl/clump offsets needed to deform
/// a generated [`Coat`] mesh cleanly from simulated guide strands each frame.
#[derive(Clone)]
pub struct CoatDeformer {
    /// Points per generated coat strand (`coat.k`, may exceed `guide_k` on
    /// shaped/braided grooms whose style curves have more steps than guides).
    pub k: usize,
    /// Points per simulated guide strand (`groom.points_per_strand`).
    pub guide_k: usize,
    /// Three guide strand indices and barycentric weights per generated strand.
    pub guides: Vec<([u32; 3], [f32; 3])>,
    /// Per generated point (`strands * k`): bind-pose offset in RAGE Z-up
    /// relative to the barycentric blend of its 3 rest guide strands
    /// (preserves curl, frizz, clumping, and style curves).
    pub rest_offsets: Vec<[f32; 3]>,
    /// Bind-pose root normal per generated strand (RAGE Z-up).
    pub normals: Vec<[f32; 3]>,
    /// Compact 1-based clump slot per generated strand (`0` = scattered/flyaway).
    pub clump_slot: Vec<u32>,
    /// Mean `rest_offsets` per unique clump slot (`num_clumps * k`, RAGE Z-up),
    /// giving each clump's bind-pose centreline offset for live `ClumpProfileMultiplier`
    /// tightening/loosening.
    pub clump_axis: Vec<[f32; 3]>,
    /// Total bind-pose arc length per generated strand (metres).
    pub strand_len: Vec<f32>,
}

impl CoatDeformer {
    /// Capture the bind-pose style/curl/clump offset of every generated coat
    /// point relative to `guide_rest` (the guide positions used when building `coat`),
    /// assuming `guide_rest` has stride `coat.k`. Use [`Self::from_coat_with_guide_k`]
    /// whenever `coat.k` may differ from `groom.points_per_strand`.
    pub fn from_coat(coat: &Coat, guide_rest: &[[f32; 3]]) -> Self {
        Self::from_coat_with_guide_k(coat, guide_rest, coat.k)
    }

    /// Capture the bind-pose style/curl/clump offset of every generated coat
    /// point (`coat.k` per strand) relative to `guide_rest` (`guide_k` points
    /// per guide strand). When `coat.k != guide_k` (e.g. braided/shaped grooms
    /// whose style curves have more steps than guides), each rest guide is
    /// linearly interpolated along its normalized curve parameter.
    pub fn from_coat_with_guide_k(coat: &Coat, guide_rest: &[[f32; 3]], guide_k: usize) -> Self {
        let k = coat.k;
        let gk = guide_k.max(1);
        let n = coat.guides.len();
        let mut rest_offsets = Vec::with_capacity(n * k);
        let mut strand_len = Vec::with_capacity(n);
        let map: Vec<(usize, usize, f32)> = (0..k)
            .map(|j| {
                if k == gk {
                    (j, j, 0.0)
                } else if k > 1 && gk > 1 {
                    let u = j as f32 * (gk - 1) as f32 / (k - 1) as f32;
                    let lo = (u.floor() as usize).min(gk - 1);
                    let hi = (lo + 1).min(gk - 1);
                    (lo, hi, u - lo as f32)
                } else {
                    (0, 0, 0.0)
                }
            })
            .collect();
        for (s, &(gd, wt)) in coat.guides.iter().enumerate() {
            let mut acc_len = 0.0f32;
            let mut prev_cp = [0.0f32; 3];
            for (j, &(lo, hi, frac)) in map.iter().enumerate() {
                let mut g = [0.0f32; 3];
                for i in 0..3 {
                    let base_g = gd[i] as usize * gk;
                    if let Some(p0) = guide_rest.get(base_g + lo) {
                        let p = if lo == hi {
                            *p0
                        } else if let Some(p1) = guide_rest.get(base_g + hi) {
                            [
                                p0[0] + (p1[0] - p0[0]) * frac,
                                p0[1] + (p1[1] - p0[1]) * frac,
                                p0[2] + (p1[2] - p0[2]) * frac,
                            ]
                        } else {
                            *p0
                        };
                        g[0] += p[0] * wt[i];
                        g[1] += p[1] * wt[i];
                        g[2] += p[2] * wt[i];
                    }
                }
                let cp = coat.points.get(s * k + j).copied().unwrap_or(g);
                if j > 0 {
                    let d = [cp[0] - prev_cp[0], cp[1] - prev_cp[1], cp[2] - prev_cp[2]];
                    acc_len += (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                }
                prev_cp = cp;
                rest_offsets.push([cp[0] - g[0], cp[1] - g[1], cp[2] - g[2]]);
            }
            strand_len.push(acc_len);
        }
        // Remap clump IDs > 0 compactly and average rest_offsets per clump centreline.
        let mut id_map: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
        let mut clump_slot = vec![0u32; n];
        let mut clump_counts: Vec<u32> = Vec::new();
        for (s, &cid) in coat.clumps.iter().enumerate().take(n) {
            if cid == 0 {
                continue;
            }
            let slot = *id_map.entry(cid).or_insert_with(|| {
                clump_counts.push(0);
                clump_counts.len() as u32
            });
            clump_slot[s] = slot;
            clump_counts[(slot - 1) as usize] += 1;
        }
        let mut clump_axis = vec![[0.0f32; 3]; clump_counts.len() * k];
        for (s, &slot) in clump_slot.iter().enumerate() {
            if slot == 0 {
                continue;
            }
            let ca = (slot - 1) as usize * k;
            let sa = s * k;
            for j in 0..k {
                clump_axis[ca + j][0] += rest_offsets[sa + j][0];
                clump_axis[ca + j][1] += rest_offsets[sa + j][1];
                clump_axis[ca + j][2] += rest_offsets[sa + j][2];
            }
        }
        for (c, &cnt) in clump_counts.iter().enumerate() {
            if cnt > 0 {
                let inv = 1.0 / cnt as f32;
                for j in 0..k {
                    for a in 0..3 {
                        clump_axis[c * k + j][a] *= inv;
                    }
                }
            }
        }
        Self {
            k,
            guide_k: gk,
            guides: coat.guides.clone(),
            rest_offsets,
            normals: coat.normals.clone(),
            clump_slot,
            clump_axis,
            strand_len,
        }
    }
}

/// Real-time XPBD/Verlet guide-strand simulator for one groom piece.
#[derive(Clone)]
pub struct HairSim {
    pub strands: usize,
    pub k: usize,
    /// Bind-pose guide positions (RAGE Z-up metres).
    pub rest_points: Vec<[f32; 3]>,
    /// Per-point inverse-mass scale `w` (`rest / 10` on retail grooms).
    pub w: Vec<f32>,
    pub sim: SimData,
    /// Per guide strand: 4 joint indices + normalized weights (`SKEL_Head` for
    /// human hair, or `A4`/`A5` multi-bone weights for animal fur).
    pub guide_skin: Vec<([u16; 4], [f32; 4])>,
    /// Per guide point: signed depth in bind-pose colliders (`<= 0.0`), so
    /// roots/sideburns resting slightly inside the head capsule don't pop out.
    pub rest_depth: Vec<f32>,
    /// Optional hat crown containment volume (bind-pose RAGE Z-up).
    pub crown: Option<Crown>,
    /// Whether this groom belongs to an animal (selects `Fur_*` context presets).
    pub is_animal: bool,
    /// Per-groom `sys+0xC8` `HairContextSetupPresetDatabase` hash (`0` when absent).
    pub context_preset: u32,
    /// Live simulated guide positions (RAGE Z-up metres).
    pub x: Vec<[f32; 3]>,
    /// Live guide velocities (RAGE Z-up m/s).
    pub v: Vec<[f32; 3]>,
    /// Current skinned target positions `B_k(t)` (RAGE Z-up metres).
    pub targets: Vec<[f32; 3]>,
    /// Current per-guide skin rotation matrices (RAGE Z-up), for rotating
    /// coat curl/clump offsets and normals cleanly with the head/body.
    pub guide_rot: Vec<Mat3>,
    /// Per-guide bind-pose unit tangents (`strands * k`, RAGE Z-up), for
    /// parallel-transporting coat curl/clump offsets along bent strands.
    rest_tangents: Vec<[f32; 3]>,
    /// Per-guide curvature-derived stiffness multiplier (`1.0` for straight/wavy
    /// hair, up to `2.5` for tightly coiled or braided guides) so curls/braids
    /// retain their silhouette under gravity and wind.
    coil_stiffness: Vec<f32>,
    /// Accumulated simulation clock (seconds) for smooth wind gusts.
    pub time: f32,
    /// Auto-sleep flag when still and windless so frame accumulation settles.
    pub sleeping: bool,
    prev_root_anchor: Option<Vec3>,
    prev_yaw_rate: f32,
    last_skin_hash: u64,
    last_cfg_hash: u64,
}

/// Similarity matrix turning RAGE Z-up `(x, y, z)` to glTF Y-up `(x, z, -y)`.
#[inline]
pub fn rage_to_yup_mat() -> Mat4 {
    Mat4::from_cols_array(&[
        1.0, 0.0, 0.0, 0.0,
        0.0, 0.0, -1.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ])
}

/// Convert glTF Y-up skinning matrices `skin_yup` to RAGE Z-up (`C^T * M * C`).
pub fn yup_skins_to_rage(skin_yup: &[Mat4]) -> Vec<Mat4> {
    let c = rage_to_yup_mat();
    let ct = c.transpose();
    skin_yup.iter().map(|m| ct * *m * c).collect()
}

/// Convert a point or vector from RAGE Z-up `(x, y, z)` to glTF Y-up `(x, z, -y)`.
#[inline]
pub fn rage_to_yup(p: [f32; 3]) -> [f32; 3] {
    [p[0], p[2], -p[1]]
}

fn mat3_orthonormal(m: Mat3) -> Mat3 {
    let x = m.x_axis.normalize_or_zero();
    let y = (m.y_axis - x * m.y_axis.dot(x)).normalize_or_zero();
    let z = x.cross(y).normalize_or_zero();
    if x.length_squared() < 0.5 || y.length_squared() < 0.5 || z.length_squared() < 0.5 {
        Mat3::IDENTITY
    } else {
        Mat3::from_cols(x, y, z)
    }
}

fn hash_slice_mats(mats: &[Mat4]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for m in mats {
        for x in m.to_cols_array() {
            // Quantize to ~1e-4 so tiny float noise doesn't prevent auto-sleep
            let q = (x * 10_000.0).round() as i32 as u32 as u64;
            h = (h ^ q).wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

fn hash_cfg(cfg: &HairSimConfig) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mix = |h: &mut u64, v: u64| *h = (*h ^ v).wrapping_mul(0x100_0000_01b3);
    mix(&mut h, cfg.context as u64);
    for f in [
        cfg.wind_speed,
        cfg.wind_yaw_deg,
        cfg.turbulence,
        cfg.gravity_scale,
        cfg.turntable_yaw_rate,
        cfg.turntable_pivot[0],
        cfg.turntable_pivot[1],
        cfg.turntable_pivot[2],
        cfg.setup.linear_density.mul,
        cfg.setup.max_softness_compliance.mul,
        cfg.setup.max_softness_compliance.add,
        cfg.setup.half_air_drag.mul,
        cfg.setup.ftl_damping.mul,
        cfg.setup.style_scale,
        cfg.setup.flyaway_clump_bias,
        cfg.setup.clump_profile_multiplier[0],
        cfg.setup.clump_profile_multiplier[1],
        cfg.setup.clump_curl_amplitude.mul,
        cfg.setup.clump_curl_amplitude.add,
        cfg.setup.clump_frizz_amplitude.mul,
        cfg.setup.clump_frizz_amplitude.add,
        cfg.setup.flyaway_curl_amplitude.add,
        cfg.setup.flyaway_frizz_amplitude.add,
    ] {
        mix(&mut h, f.to_bits() as u64);
    }
    h
}

/// Smooth 3D turbulent wind gust vector at world position `p` and time `t`.
#[inline]
fn wind_gust(wind: Vec3, p: Vec3, t: f32, turb: f32) -> Vec3 {
    let speed = wind.length();
    if speed < 1e-4 {
        return Vec3::ZERO;
    }
    let dir = wind / speed;
    let side = if dir.z.abs() < 0.9 {
        dir.cross(Vec3::Z).normalize_or_zero()
    } else {
        Vec3::X
    };
    let up = side.cross(dir);
    let phase = t * (2.2 + speed * 0.25) + p.x * 5.3 + p.y * 4.7 + p.z * 3.9;
    let g1 = (phase).sin() * 0.6 + (phase * 1.93 + 1.1).cos() * 0.4;
    let g2 = (phase * 1.37 - p.z * 6.1).cos() * 0.65 + (t * 4.1 + p.x * 8.0).sin() * 0.35;
    let g3 = (phase * 0.89 + p.y * 5.1).sin();
    let amp = speed * 0.35 * turb;
    wind + dir * (amp * 0.55 * g1) + side * (amp * 0.75 * g2) + up * (amp * 0.35 * g3)
}

impl HairSim {
    /// Create a live simulator from a [`Groom`] with `SimData`.
    /// `rest_points` must be the stored bind-pose guide points (captured before
    /// any static `Groom::settle_in` pass); `initial_points` may be the
    /// pre-settled guide points (or bind-pose points) so `t = 0` matches the
    /// displayed coat with zero pop.
    /// `guide_skin` has one `([joint; 4], [weight; 4])` per guide strand.
    pub fn new(
        groom: &Groom,
        rest_points: Vec<[f32; 3]>,
        initial_points: Vec<[f32; 3]>,
        guide_skin: Vec<([u16; 4], [f32; 4])>,
        bind_colliders: Option<&Colliders>,
        crown: Option<Crown>,
        is_animal: bool,
    ) -> Option<Self> {
        let sim = groom.sim.clone()?;
        let k = groom.points_per_strand;
        let n = groom.strands * k;
        if k < 2 || n == 0 || sim.c.len() != n || sim.rest.len() != n || groom.w.len() != n {
            return None;
        }
        if !sim.leash.is_empty() && sim.leash.len() != n {
            return None;
        }
        let rest_pts = if rest_points.len() == n { rest_points } else { groom.points.clone() };
        let x = if initial_points.len() == n { initial_points } else { rest_pts.clone() };
        let rest_depth: Vec<f32> = match bind_colliders {
            Some(c) => rest_pts.iter().map(|p| c.dist(*p).min(0.0)).collect(),
            None => vec![0.0; n],
        };
        let skin = if guide_skin.len() == groom.strands {
            guide_skin
        } else {
            vec![([0; 4], [1.0, 0.0, 0.0, 0.0]); groom.strands]
        };
        let targets = rest_pts.clone();
        let mut rest_tangents = vec![[0.0, 0.0, -1.0]; n];
        let mut coil_stiffness = vec![1.0f32; groom.strands];
        let twist_boost = if groom.twist.iter().any(|t| t[0] > 32 || t[1] > 32) { 0.35 } else { 0.0 };
        let curl_boost = if groom.curl.iter().any(|c| c.curl_freq.max(c.noise_freq) > 2.0 && c.curl.max(c.noise) > 0.004) { 0.25 } else { 0.0 };
        for s in 0..groom.strands {
            let at = s * k;
            let mut turn_sum = 0.0f32;
            let mut turn_cnt = 0u32;
            let mut prev_seg = Vec3::ZERO;
            for j in 0..k {
                let a = Vec3::from(x[at + j.saturating_sub(1)]);
                let b = Vec3::from(x[at + (j + 1).min(k - 1)]);
                let t = (b - a).normalize_or_zero();
                if t.length_squared() > 0.5 {
                    rest_tangents[at + j] = t.to_array();
                }
                if j > 0 {
                    let seg = (Vec3::from(rest_pts[at + j]) - Vec3::from(rest_pts[at + j - 1])).normalize_or_zero();
                    if prev_seg.length_squared() > 0.5 && seg.length_squared() > 0.5 {
                        turn_sum += prev_seg.dot(seg).clamp(-1.0, 1.0).acos();
                        turn_cnt += 1;
                    }
                    prev_seg = seg;
                }
            }
            let mean_turn = if turn_cnt > 0 { turn_sum / turn_cnt as f32 } else { 0.0 };
            // Straight/wavy guides (<= ~10 deg/segment) stay at 1.0; tightly coiled/braided
            // guides gain smooth bend-compliance stiffening up to 2.5x.
            let geom_boost = ((mean_turn - 0.18).max(0.0) * 2.2).min(1.25);
            coil_stiffness[s] = (1.0 + geom_boost + twist_boost + curl_boost).clamp(1.0, 2.5);
        }
        Some(Self {
            strands: groom.strands,
            k,
            rest_points: rest_pts,
            w: groom.w.clone(),
            sim,
            guide_skin: skin,
            rest_depth,
            crown,
            is_animal,
            context_preset: groom.context_preset,
            x,
            v: vec![[0.0; 3]; n],
            targets,
            guide_rot: vec![Mat3::IDENTITY; groom.strands],
            rest_tangents,
            coil_stiffness,
            time: 0.0,
            sleeping: false,
            prev_root_anchor: None,
            prev_yaw_rate: 0.0,
            last_skin_hash: 0,
            last_cfg_hash: 0,
        })
    }

    /// Build single-bone `guide_skin` (e.g. `SKEL_Head` for human hair) or
    /// `A4`/`A5` multi-bone skinning (for animal fur).
    pub fn build_guide_skin(
        groom: &Groom,
        joint_by_hash: &std::collections::HashMap<u32, u16>,
        fallback_joint: u16,
    ) -> Vec<([u16; 4], [f32; 4])> {
        (0..groom.strands)
            .map(|s| {
                if let Some((j, wb)) = groom.guide_skin(s, joint_by_hash) {
                    let sum = wb.iter().map(|&x| x as f32).sum::<f32>().max(1.0);
                    (j, wb.map(|x| x as f32 / sum))
                } else {
                    ([fallback_joint, 0, 0, 0], [1.0, 0.0, 0.0, 0.0])
                }
            })
            .collect()
    }

    /// Reset simulated guides back to the current skinned pose with zero velocity.
    pub fn reset(&mut self, skin_rage: &[Mat4]) {
        self.update_targets(skin_rage);
        self.x.copy_from_slice(&self.targets);
        self.v.fill([0.0; 3]);
        self.prev_root_anchor = self.targets.first().copied().map(Vec3::from);
        self.prev_yaw_rate = 0.0;
        self.sleeping = false;
    }

    /// Skin `rest_points` into `targets` and update per-guide rotation matrices.
    fn update_targets(&mut self, skin_rage: &[Mat4]) {
        let k = self.k;
        let rest = &self.rest_points;
        let gskin = &self.guide_skin;
        self.targets
            .par_chunks_mut(k)
            .zip(self.guide_rot.par_iter_mut())
            .enumerate()
            .for_each(|(s, (tgt, rot))| {
                let (js, ws) = gskin[s];
                let mut m = Mat4::ZERO;
                let mut wsum = 0.0f32;
                for i in 0..4 {
                    if ws[i] > 1e-6 {
                        let jm = skin_rage.get(js[i] as usize).copied().unwrap_or(Mat4::IDENTITY);
                        m += jm * ws[i];
                        wsum += ws[i];
                    }
                }
                if wsum < 1e-5 {
                    m = Mat4::IDENTITY;
                }
                *rot = mat3_orthonormal(Mat3::from_mat4(m));
                let at = s * k;
                for j in 0..k {
                    tgt[j] = m.transform_point3(Vec3::from(rest[at + j])).to_array();
                }
            });
    }

    /// Advance the live hair simulation by `frame_dt` seconds.
    ///
    /// Returns `true` when guide positions changed and the GPU vertex buffer
    /// should be refreshed, or `false` when the simulation is asleep.
    pub fn step(
        &mut self,
        frame_dt: f32,
        skin_rage: &[Mat4],
        live_colliders: Option<&Colliders>,
        cfg: &HairSimConfig,
    ) -> bool {
        let dt_total = frame_dt.clamp(1.0 / 240.0, 1.0 / 20.0);
        let skin_h = hash_slice_mats(skin_rage);
        let cfg_h = hash_cfg(cfg);
        let yaw_rate = cfg.turntable_yaw_rate;
        let yaw_accel = ((yaw_rate - self.prev_yaw_rate) / dt_total).clamp(-40.0, 40.0);
        let moving_inputs = skin_h != self.last_skin_hash
            || cfg_h != self.last_cfg_hash
            || cfg.wind_speed.abs() > 1e-4
            || yaw_rate.abs() > 1e-4
            || yaw_accel.abs() > 1e-3;
        if self.sleeping && !moving_inputs {
            return false;
        }
        self.sleeping = false;
        self.last_skin_hash = skin_h;
        self.last_cfg_hash = cfg_h;
        self.prev_yaw_rate = yaw_rate;

        self.update_targets(skin_rage);

        // On the very first step, transform initial bind-pose guides into the
        // current posed skeleton frame so starting with a turned head or clip
        // never injects a frame-1 velocity spike.
        if self.prev_root_anchor.is_none() {
            let k = self.k;
            let gskin = &self.guide_skin;
            self.x.par_chunks_mut(k).enumerate().for_each(|(s, xs)| {
                let (js, ws) = gskin[s];
                let mut m = Mat4::ZERO;
                let mut wsum = 0.0f32;
                for i in 0..4 {
                    if ws[i] > 1e-6 {
                        let jm = skin_rage.get(js[i] as usize).copied().unwrap_or(Mat4::IDENTITY);
                        m += jm * ws[i];
                        wsum += ws[i];
                    }
                }
                if wsum >= 1e-5 {
                    for p in xs.iter_mut() {
                        *p = m.transform_point3(Vec3::from(*p)).to_array();
                    }
                }
            });
            self.v.fill([0.0; 3]);
            self.prev_root_anchor = self.targets.first().copied().map(Vec3::from);
        } else if let Some(root0) = self.targets.first().copied().map(Vec3::from) {
            // Guard against large animation/pose teleports so hair doesn't explode
            // when switching clips or scrubbing the timeline bar.
            if let Some(prev) = self.prev_root_anchor {
                if root0.distance_squared(prev) > 0.35 * 0.35 {
                    self.x.copy_from_slice(&self.targets);
                    self.v.fill([0.0; 3]);
                }
            }
            self.prev_root_anchor = Some(root0);
        }

        // Head matrix (and its inverse) for live hat crown containment in bind-pose head space.
        let crown_xform = self.crown.map(|cr| {
            let head_j = self.guide_skin.first().map(|g| g.0[0] as usize).unwrap_or(0);
            let hm = skin_rage.get(head_j).copied().unwrap_or(Mat4::IDENTITY);
            let hm_inv = if hm.determinant().abs() > 1e-8 { hm.inverse() } else { Mat4::IDENTITY };
            (cr, hm, hm_inv)
        });

        // Fixed 120 Hz substepping (1..4 substeps per frame) for smooth XPBD stability.
        let substeps = ((dt_total * 120.0).ceil() as usize).clamp(1, 4);
        let dt = dt_total / substeps as f32;
        let mut max_moved = 0.0f32;
        for _ in 0..substeps {
            self.time += dt;
            let moved = self.step_sub(dt, live_colliders, crown_xform.as_ref(), cfg, yaw_accel);
            max_moved = max_moved.max(moved);
        }

        // Auto-sleep when calm and converged so still-camera TAA settles cleanly.
        if !moving_inputs && max_moved < 2.0e-5 {
            self.sleeping = true;
        }
        true
    }

    fn step_sub(
        &mut self,
        dt: f32,
        colliders: Option<&Colliders>,
        crown: Option<&(Crown, Mat4, Mat4)>,
        cfg: &HairSimConfig,
        yaw_accel: f32,
    ) -> f32 {
        let k = self.k;
        let sim = &self.sim;
        let setup = &cfg.setup;
        let g_vec = cfg.gravity_vec();
        let wind = cfg.wind_vec();
        let wind_on = wind.length_squared() > 1e-6;
        let omega = cfg.turntable_yaw_rate;
        let rot_on = omega.abs() > 1e-4 || yaw_accel.abs() > 1e-3;
        let pivot = Vec3::from(cfg.turntable_pivot);
        let turb = (setup.air_turbulence.mul + setup.air_turbulence.add).max(0.0) * cfg.turbulence;

        // Retail HairContextSetupDatabase parameters
        let damp_rate = setup.velocity_damping.apply(sim.damping).max(0.0);
        // Mild baseline damping (1.2/s) when a groom stores 0 so live hair settles smoothly.
        let damp = (1.0 - dt * (damp_rate + 1.2)).clamp(1.0e-6, 1.0);
        let v_clamp = setup.velocity_clamping.apply(sim.velocity_clamping).clamp(0.5, 25.0);
        let ftl_damp = (0.28 * setup.ftl_damping.mul + setup.ftl_damping.add).clamp(0.0, 0.92);
        let sim_thick = (0.002 * setup.simulation_thickness.mul + setup.simulation_thickness.add).clamp(0.0, 0.025);
        let friction = (0.15 * setup.collision_friction.mul + setup.collision_friction.add).clamp(0.0, 0.95);
        let air_drag = (0.22 * setup.half_air_drag.mul + setup.half_air_drag.add).max(0.0);
        let air_occ = setup.air_occlusion.apply(0.5).clamp(0.0, 1.0);
        let soft_mul = setup.max_softness_compliance.mul.max(0.05);
        let soft_add = setup.max_softness_compliance.add.max(0.0);
        let bend_mul = setup.max_local_softness_compliance.mul.max(0.05);
        let bend_add = setup.max_local_softness_compliance.add.max(0.0);

        // Leash time-scale & exponent (exact smh_sim_1 equations)
        let ex = 3.0 * sim.leash_e as f32 / 255.0;
        let (lo, hi) = (
            (0.8 - 0.00235 * sim.leash_e as f32).max(0.0),
            (1.2 + 0.00235 * sim.leash_e as f32).min(2.0),
        );
        let m_leash = lo + 15.0 * dt * (hi - lo);
        let inv_dt = 1.0 / dt;
        let inv_dt2 = inv_dt * inv_dt;
        let sim_time = self.time;

        let targets = &self.targets;
        let w_arr = &self.w;
        let rest_depth = &self.rest_depth;
        let coil_stiff = &self.coil_stiffness;

        let max_moved = self
            .x
            .par_chunks_mut(k)
            .zip(self.v.par_chunks_mut(k))
            .enumerate()
            .map(|(s, (xs, vs))| {
                let at = s * k;
                let b = &targets[at..at + k];
                let coil = coil_stiff.get(s).copied().unwrap_or(1.0);
                let mut start = [[0.0f32; 3]; 64];
                let use_stack = k <= 64;
                let start_heap = if use_stack { Vec::new() } else { xs.to_vec() };
                if use_stack {
                    start[..k].copy_from_slice(xs);
                }
                let start_sl: &[[f32; 3]] = if use_stack { &start[..k] } else { &start_heap };

                // Root stays pinned to the skinned scalp/skin point.
                let root_prev = Vec3::from(start_sl[0]);
                let root_now = Vec3::from(b[0]);
                xs[0] = b[0];
                vs[0] = ((root_now - root_prev) * inv_dt).clamp_length_max(v_clamp).to_array();

                let mut hit_col = [false; 64];
                let mut hit_heap = if use_stack { Vec::new() } else { vec![false; k] };
                let hit_sl: &mut [bool] = if use_stack { &mut hit_col[..k] } else { &mut hit_heap };

                let total = sim.rest[at].max(1.0e-6);

                // 1. External forces (gravity + aerodynamic wind + turntable inertia) + softness pull + collider push-out
                for j in 1..k {
                    let aj = w_arr[at + j].max(0.0);
                    let frac = j as f32 / (k - 1).max(1) as f32;
                    let mut vel = Vec3::from(vs[j]);
                    let mut acc = g_vec;
                    let p_cur = Vec3::from(start_sl[j]);
                    let mut v_air = Vec3::ZERO;
                    if wind_on {
                        v_air += wind_gust(wind, p_cur, sim_time, turb);
                    }
                    if rot_on {
                        // Rotating-frame inertial accelerations about RAGE +Z:
                        // centrifugal (omega^2 * r_xy), Coriolis (-2 * omega x v),
                        // Euler (-alpha x r), plus relative airflow (-omega x r).
                        let r = p_cur - pivot;
                        let r_xy = Vec3::new(r.x, r.y, 0.0);
                        let a_cent = r_xy * (omega * omega);
                        let a_cor = Vec3::new(2.0 * omega * vel.y, -2.0 * omega * vel.x, 0.0);
                        let a_euler = Vec3::new(yaw_accel * r.y, -yaw_accel * r.x, 0.0);
                        acc += (a_cent + a_cor + a_euler).clamp_length_max(60.0);
                        v_air += Vec3::new(omega * r.y, -omega * r.x, 0.0);
                    }
                    if wind_on || rot_on {
                        let v_rel = v_air - vel;
                        let rel_spd = v_rel.length();
                        // Root-to-tip wind exposure ramps up away from the scalp
                        let exposure = (0.35 + 0.65 * frac) * (1.0 - 0.4 * air_occ);
                        let f_air = v_rel * (air_drag * exposure * rel_spd);
                        acc += f_air.clamp_length_max(80.0);
                    }
                    vel = (vel + acc * dt) * damp;
                    vel = vel.clamp_length_max(v_clamp);

                    let mut p = p_cur + vel * dt;
                    let bj = Vec3::from(b[j]);
                    let c_base = (sim.c[at + j] * soft_mul + soft_add * frac * 0.25) / (1.0 + 0.22 * (coil - 1.0));
                    let dist = p.distance(bj);
                    let radius = if sim.leash.is_empty() {
                        4.0 * aj * c_base
                    } else {
                        sim.leash[at + j] * (1.0 + 0.25 * (soft_mul - 1.0).max(0.0))
                    };
                    let cs = if ex > 0.0 {
                        c_base * m_leash * (radius / dist.max(1.0e-9)).powf(ex).min(1.0e6)
                    } else {
                        c_base
                    };
                    let pull_f = 1.0 / (1.0 + aj * cs * inv_dt2);
                    p += (bj - p) * pull_f;

                    if let Some(col) = colliders {
                        let target_d = if rest_depth[at + j] < 0.0 { rest_depth[at + j] } else { sim_thick };
                        let pushed = col.push_out_margin(p.to_array(), target_d);
                        let pv = Vec3::from(pushed);
                        if pv.distance_squared(p) > 1.0e-10 {
                            hit_sl[j] = true;
                            p = pv;
                        }
                    }
                    xs[j] = p.to_array();
                    vs[j] = vel.to_array();
                }

                // 2. Follow-the-leader distance projection + FTL damping + bend constraint
                let mut remaining = total;
                for j in 1..k {
                    let lj = sim.rest[at + j].max(1.0e-6);
                    let prev = Vec3::from(xs[j - 1]);
                    let cur = Vec3::from(xs[j]);
                    let ahead = if j + 1 < k {
                        let nxt = Vec3::from(xs[j + 1]);
                        let l_next = sim.rest[at + j + 1].max(1.0e-6);
                        let stretch = cur.distance(nxt) / l_next - 1.0;
                        (stretch * 2.0 * (1.0 - lj / remaining.max(1.0e-6)).clamp(0.0, 1.0)).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    remaining -= lj;
                    let toward = if j + 1 < k {
                        (cur - prev) + (Vec3::from(xs[j + 1]) - cur) * ahead
                    } else {
                        cur - prev
                    };
                    let dir = if toward.length_squared() > 1.0e-18 {
                        toward.normalize()
                    } else {
                        (Vec3::from(b[j]) - Vec3::from(b[j - 1])).normalize_or_zero()
                    };
                    let proj = prev + dir * lj;
                    let corr = proj - cur;
                    xs[j] = proj.to_array();
                    // FTL damping: bleed part of the projection impulse into the child segment
                    if ftl_damp > 0.0 && j + 1 < k {
                        let child_v = Vec3::from(vs[j + 1]) - corr * (ftl_damp * inv_dt);
                        vs[j + 1] = child_v.clamp_length_max(v_clamp).to_array();
                    }

                    if sim.bend_on && j >= 2 {
                        let u = (Vec3::from(b[j - 2]) - Vec3::from(b[j - 1])).normalize_or_zero();
                        let wv = (Vec3::from(xs[j - 2]) - Vec3::from(xs[j - 1])).normalize_or_zero();
                        let cq = u.dot(wv);
                        let axis = u.cross(wv);
                        let rest_seg = Vec3::from(b[j]) - Vec3::from(b[j - 1]);
                        let target = if cq > -0.999 {
                            rest_seg * cq + axis.cross(rest_seg) + axis * (axis.dot(rest_seg) / (1.0 + cq))
                        } else {
                            rest_seg
                        };
                        let d_col = colliders.map_or(0.0, |c| c.damp(xs[j]));
                        let cb_base = (sim.bend[at + j].max(0.0) * bend_mul + bend_add * 0.1) / coil;
                        let cb = (cb_base + 0.3937 * (127.0 * d_col.powi(8)).floor())
                            .max(0.001 * (1.0 / (360.0 * dt)).min(1.0));
                        let aj = w_arr[at + j].max(0.0);
                        let h = 0.5 / (1.0 + aj * cb * inv_dt2);
                        let delta = (target - (Vec3::from(xs[j]) - Vec3::from(xs[j - 1]))) * h;
                        xs[j] = (Vec3::from(xs[j]) + delta).to_array();
                        if j - 1 > 0 {
                            xs[j - 1] = (Vec3::from(xs[j - 1]) - delta).to_array();
                        }
                    }
                }

                // 3. Hat crown containment + final collider & garment surface clearance
                if let Some(&(cr, hm, hm_inv)) = crown {
                    for p in xs.iter_mut().skip(1) {
                        let local = hm_inv.transform_point3(Vec3::from(*p)).to_array();
                        let contained = cr.contain(local);
                        *p = hm.transform_point3(Vec3::from(contained)).to_array();
                    }
                }
                if let Some(col) = colliders {
                    for j in 1..k {
                        let target_d = if rest_depth[at + j] < 0.0 { rest_depth[at + j] } else { sim_thick };
                        let pushed = col.push_out_margin(xs[j], target_d);
                        if Vec3::from(pushed).distance_squared(Vec3::from(xs[j])) > 1.0e-10 {
                            hit_sl[j] = true;
                            xs[j] = pushed;
                        }
                    }
                    if let Some(sf) = col.surface.as_ref() {
                        for j in 1..k {
                            if let Some(lifted) = sf.lift(xs[j]) {
                                hit_sl[j] = true;
                                xs[j] = lifted;
                            }
                        }
                    }
                }

                // 4. Derive post-constraint velocities (with collision friction & velocity clamp)
                let mut strand_moved = 0.0f32;
                for j in 1..k {
                    let disp = Vec3::from(xs[j]) - Vec3::from(start_sl[j]);
                    strand_moved = strand_moved.max(disp.length());
                    let mut v_new = disp * inv_dt;
                    if hit_sl[j] {
                        v_new *= 1.0 - friction;
                    }
                    vs[j] = v_new.clamp_length_max(v_clamp).to_array();
                }
                strand_moved
            })
            .reduce(|| 0.0f32, f32::max);

        max_moved
    }

    /// Evaluate deformed generated strand centreline positions (glTF Y-up) and
    /// unit tangents (glTF Y-up) for a [`CoatDeformer`] with neutral (`Dry`) styling.
    ///
    /// Parallelized over strands via `rayon` into caller-owned flat output slice
    /// `(pos, tan, nrm)` per point (`strands * k`).
    pub fn deform_coat_centrelines(&self, deform: &CoatDeformer, out: &mut [([f32; 3], [f32; 3], [f32; 3])]) {
        self.deform_coat_centrelines_styled(deform, &HairContextSetup::default(), out);
    }

    /// Evaluate deformed generated strand centreline positions (glTF Y-up),
    /// unit tangents, and root normals for a [`CoatDeformer`], applying the
    /// live retail `rage__crsmHairContextSetupDatabase` clumping, curl, frizz,
    /// direction-randomness, flyaway-bias, and style-scale modifiers in each
    /// strand's transported tangent frame.
    ///
    /// When `setup` has no active style modifiers (`Dry` / `Default_NoChange`),
    /// runs the exact zero-overhead bind-offset transport path.
    pub fn deform_coat_centrelines_styled(
        &self,
        deform: &CoatDeformer,
        setup: &HairContextSetup,
        out: &mut [([f32; 3], [f32; 3], [f32; 3])],
    ) {
        let gk = self.k;
        let ck = deform.k;
        if deform.guide_k != gk || ck == 0 || gk == 0 || out.len() != deform.guides.len() * ck {
            return;
        }
        let x = &self.x;
        let rots = &self.guide_rot;
        let rest_tans = &self.rest_tangents;
        let guides = &deform.guides;
        let offs = &deform.rest_offsets;
        let nrms = &deform.normals;
        let clump_slot = &deform.clump_slot;
        let clump_axis = &deform.clump_axis;
        let strand_len = &deform.strand_len;
        let styled = setup.has_style_mods();

        // Precompute per-guide-point local frame rotations (from bind tangent ->
        // live simulated tangent, anchored to the root bone rotation) so curl
        // and clump offsets follow curved/windblown strands cleanly without tip flaring.
        let mut live_rots = vec![Mat3::IDENTITY; self.strands * gk];
        let mut live_tans = vec![Vec3::Z; self.strands * gk];
        live_rots
            .par_chunks_mut(gk)
            .zip(live_tans.par_chunks_mut(gk))
            .enumerate()
            .for_each(|(g, (dst, td))| {
                let root_r = rots.get(g).copied().unwrap_or(Mat3::IDENTITY);
                let at = g * gk;
                for j in 0..gk {
                    let rt_world = (root_r * Vec3::from(rest_tans[at + j])).normalize_or_zero();
                    let a = Vec3::from(x[at + j.saturating_sub(1)]);
                    let b = Vec3::from(x[at + (j + 1).min(gk - 1)]);
                    let lt = (b - a).normalize_or_zero();
                    td[j] = if lt.length_squared() > 0.5 { lt } else { rt_world };
                    let bend_q = if rt_world.length_squared() > 0.5 && lt.length_squared() > 0.5 {
                        glam::Quat::from_rotation_arc(rt_world, lt)
                    } else {
                        glam::Quat::IDENTITY
                    };
                    dst[j] = Mat3::from_quat(bend_q) * root_r;
                }
            });
        let live_quats: Vec<glam::Quat> = if ck != gk {
            live_rots.iter().map(|m| glam::Quat::from_mat3(m).normalize()).collect()
        } else {
            Vec::new()
        };
        let map: Vec<(usize, usize, f32)> = (0..ck)
            .map(|j| {
                if ck == gk {
                    (j, j, 0.0)
                } else if ck > 1 && gk > 1 {
                    let u = j as f32 * (gk - 1) as f32 / (ck - 1) as f32;
                    let lo = (u.floor() as usize).min(gk - 1);
                    let hi = (lo + 1).min(gk - 1);
                    (lo, hi, u - lo as f32)
                } else {
                    (0, 0, 0.0)
                }
            })
            .collect();

        // Pre-unpack context styling modifiers once outside the per-strand loop.
        let style_scale = setup.style_scale.clamp(0.0, 2.0);
        let bias = setup.flyaway_clump_bias.clamp(-1.0, 1.0);
        let prof_scale = setup.clump_profile_multiplier[0].clamp(0.05, 2.5);
        let prof_exp = setup.clump_profile_multiplier[1].clamp(0.05, 4.0);
        let rad_w = setup.clump_radius_width_multiplier.apply(1.0).clamp(0.15, 2.5);
        let rad_l = setup.clump_radius_length_multiplier.apply(1.0).clamp(0.25, 2.5);
        let clump_existing_damp = (0.5 * (setup.clump_curl_amplitude.mul + setup.clump_frizz_amplitude.mul)).clamp(0.1, 2.0);
        let fly_existing_damp = (0.5 * (setup.flyaway_curl_amplitude.mul + setup.flyaway_frizz_amplitude.mul)).clamp(0.1, 2.0);
        let clump_add_style = crate::hairgen::Style {
            bend: 0.0,
            fade: setup.clump_curl_frizz_start.apply(0.04).clamp(0.005, 0.25),
            noise: setup.clump_frizz_amplitude.add.clamp(0.0, 0.03),
            curl: setup.clump_curl_amplitude.add.clamp(0.0, 0.03),
            noise_freq: setup.clump_frizz_frequency.apply(0.0).max(0.0),
            curl_freq: setup.clump_curl_frequency.apply(0.0).max(0.0),
        };
        let fly_add_style = crate::hairgen::Style {
            bend: 0.0,
            fade: setup.flyaway_curl_frizz_start.apply(0.04).clamp(0.005, 0.25),
            noise: setup.flyaway_frizz_amplitude.add.clamp(0.0, 0.03),
            curl: setup.flyaway_curl_amplitude.add.clamp(0.0, 0.03),
            noise_freq: setup.flyaway_frizz_frequency.apply(0.0).max(0.0),
            curl_freq: setup.flyaway_curl_frequency.apply(0.0).max(0.0),
        };
        let clump_dir_rand = setup.clump_direction_randomness.add.clamp(0.0, 0.5);
        let fly_dir_rand = setup.flyaway_direction_randomness.add.clamp(0.0, 0.5);
        let inv_km1 = 1.0 / (ck - 1).max(1) as f32;

        out.par_chunks_mut(ck).enumerate().for_each(|(s, dst)| {
            let (gd, wt) = guides[s];
            let g0 = (gd[0] as usize).min(self.strands.saturating_sub(1));
            let root_rot = rots.get(g0).copied().unwrap_or(Mat3::IDENTITY);
            let nrm_r = root_rot * Vec3::from(nrms[s]);
            let nrm_unit = nrm_r.normalize_or_zero();
            let nrm_y = rage_to_yup(nrm_unit.to_array());
            let base = s * ck;
            let sample_guide = |lo: usize, hi: usize, frac: f32| -> Vec3 {
                let mut p = Vec3::ZERO;
                for i in 0..3 {
                    let gbase = gd[i] as usize * gk;
                    if let Some(&gp0) = x.get(gbase + lo) {
                        let gp = if lo == hi {
                            Vec3::from(gp0)
                        } else if let Some(&gp1) = x.get(gbase + hi) {
                            Vec3::from(gp0).lerp(Vec3::from(gp1), frac)
                        } else {
                            Vec3::from(gp0)
                        };
                        p += gp * wt[i];
                    }
                }
                p
            };
            let sample_rot = |lo: usize, hi: usize, frac: f32| -> Mat3 {
                if lo == hi || live_quats.is_empty() {
                    live_rots[g0 * gk + lo]
                } else {
                    Mat3::from_quat(live_quats[g0 * gk + lo].slerp(live_quats[g0 * gk + hi], frac))
                }
            };

            if !styled {
                for (j, &(lo, hi, frac)) in map.iter().enumerate() {
                    let mut p = sample_guide(lo, hi, frac);
                    let local_r = sample_rot(lo, hi, frac);
                    p += local_r * Vec3::from(offs[base + j]);
                    dst[j].0 = rage_to_yup(p.to_array());
                    dst[j].2 = nrm_y;
                }
            } else {
                let slot = clump_slot.get(s).copied().unwrap_or(0);
                let slen = strand_len.get(s).copied().unwrap_or(0.0);
                let seed = crate::hairgen::pcg_bits((s as u32).wrapping_mul(747_796_405).wrapping_add(2_891_336_453));
                let u_fly = (seed & 0xffff) as f32 * (1.0 / 65536.0);
                let r_phase = ((seed >> 16) & 0xffff) as f32 * (1.0 / 65536.0);
                let dir_tab = crate::hairgen::TABLE[(crate::hairgen::pcg_bits(seed ^ 0x9e37_79b9) & 63) as usize];
                let promoted_flyaway = slot > 0 && bias < 0.0 && u_fly < -bias;
                let wet_pulled_flyaway = slot == 0 && bias > 0.0 && u_fly < bias;
                let is_clumped = slot > 0 && !promoted_flyaway;
                let ca_base = if slot > 0 { (slot - 1) as usize * ck } else { 0 };

                for (j, &(lo, hi, frac)) in map.iter().enumerate() {
                    let mut p = sample_guide(lo, hi, frac);
                    let local_r = sample_rot(lo, hi, frac);
                    let raw_off = Vec3::from(offs[base + j]);
                    if j == 0 {
                        // Root stays strictly pinned to the scalp/skin.
                        p += local_r * raw_off;
                    } else {
                        let t = j as f32 * inv_km1;
                        let s_arc = t * slen;
                        let mod_off = if is_clumped {
                            let axis = Vec3::from(clump_axis[ca_base + j]);
                            let rel = raw_off - axis;
                            let prof = 1.0 + (prof_scale - 1.0) * t.powf(prof_exp);
                            let rw = 1.0 + (rad_w - 1.0) * t;
                            let target_scale = (prof * rw * clump_existing_damp * style_scale).clamp(0.05, 3.0);
                            let eff_scale = 1.0 + (target_scale - 1.0) * t.sqrt();
                            axis + rel * eff_scale
                        } else if wet_pulled_flyaway {
                            let pull = (1.0 - 0.55 * bias * t).clamp(0.2, 1.0);
                            raw_off * (pull * fly_existing_damp * style_scale).clamp(0.1, 2.0)
                        } else {
                            let splay = if promoted_flyaway { 1.0 + 0.35 * (-bias) * t } else { 1.0 };
                            raw_off * (splay * fly_existing_damp * style_scale).clamp(0.1, 2.5)
                        };
                        p += local_r * mod_off;

                        // Additive retail curl, frizz, and direction-randomness in live tangent frame.
                        let add_st = if is_clumped { &clump_add_style } else { &fly_add_style };
                        let dir_r = if is_clumped { clump_dir_rand } else { fly_dir_rand };
                        let extra_fly = if promoted_flyaway { 0.005 * (-bias) * t } else { 0.0 };
                        if !add_st.is_flat() || dir_r > 1e-5 || extra_fly > 1e-5 {
                            let tn = if lo == hi {
                                live_tans[g0 * gk + lo]
                            } else {
                                let t_lerp = live_tans[g0 * gk + lo].lerp(live_tans[g0 * gk + hi], frac);
                                t_lerp.try_normalize().unwrap_or(live_tans[g0 * gk + lo])
                            };
                            let mut ax = nrm_unit - tn * nrm_unit.dot(tn);
                            if ax.length_squared() < 1e-6 {
                                let fallback = if tn.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
                                ax = fallback - tn * fallback.dot(tn);
                            }
                            let x_ax = ax.normalize_or_zero();
                            let y_ax = tn.cross(x_ax);
                            let mut d2 = if !add_st.is_flat() {
                                let o = crate::hairgen::style_offset(add_st, seed, r_phase, s_arc);
                                [o[0] * rad_l, o[1] * rad_l]
                            } else {
                                [0.0, 0.0]
                            };
                            let drift = (dir_r * s_arc * 0.22 * t + extra_fly).min(0.025);
                            d2[0] += dir_tab[0] * drift;
                            d2[1] += dir_tab[1] * drift;
                            let disp = (x_ax * d2[0] + y_ax * d2[1]).clamp_length_max(0.035);
                            p += disp;
                        }
                    }
                    dst[j].0 = rage_to_yup(p.to_array());
                    dst[j].2 = nrm_y;
                }
            }

            for j in 0..ck {
                let a = Vec3::from(dst[j.saturating_sub(1)].0);
                let b = Vec3::from(dst[(j + 1).min(ck - 1)].0);
                let t = (b - a).normalize_or_zero();
                dst[j].1 = if t.length_squared() > 0.5 { t.to_array() } else { [0.0, 1.0, 0.0] };
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groom::Groom;

    fn test_groom(k: usize, c: f32) -> Groom {
        let l = 0.03f32;
        let points: Vec<[f32; 3]> = (0..k).map(|j| [j as f32 * l, 0.0, 1.0]).collect();
        let rest: Vec<f32> = (0..k).map(|j| if j == 0 { l * (k - 1) as f32 } else { l }).collect();
        let w: Vec<f32> = rest.iter().map(|r| r / 10.0).collect();
        let cs: Vec<f32> = (0..k).map(|j| if j == 0 { 0.0 } else { c }).collect();
        Groom {
            tint_weight: 1.0,
            strands: 1,
            points_per_strand: k,
            points,
            w,
            roots: vec![],
            lengths: vec![l * (k - 1) as f32],
            root_uv: vec![],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![],
            width: 0.0003,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 0,
            length_var: [0.0, 1.0],
            head: vec![],
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![],
            clump_type: 0,
            guide_tri: vec![],
            twist: vec![],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: Some(SimData {
                c: cs,
                bend: vec![5.0; k],
                bend_on: true,
                rest,
                velocity_clamping: 10.0,
                damping: 2.0,
                leash: vec![],
                leash_e: 0,
            }),
        }
    }

    #[test]
    fn gravity_drapes_wind_deflects_and_underwater_floats() {
        let g = test_groom(8, 25.0);
        let skins = [Mat4::IDENTITY];

        // 1. Dry gravity drapes downward (-Z)
        let mut dry = HairSim::new(&g, g.points.clone(), g.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], None, None, false).unwrap();
        let cfg_dry = HairSimConfig::default();
        for _ in 0..90 {
            dry.step(1.0 / 60.0, &skins, None, &cfg_dry);
        }
        assert!(dry.x[7][2] < 0.90, "expected gravity sag, tip z={}", dry.x[7][2]);
        // Root remains strictly pinned
        assert_eq!(dry.x[0], [0.0, 0.0, 1.0]);

        // 2. Crosswind (+Y, 15 m/s) blows the tip strongly in +Y
        let mut windy = dry.clone();
        let cfg_wind = HairSimConfig {
            context: HairContextKind::Windy,
            setup: HairContextKind::Windy.default_setup(),
            wind_speed: 15.0,
            wind_yaw_deg: 90.0,
            turbulence: 0.5,
            gravity_scale: 1.0,
            ..Default::default()
        };
        for _ in 0..90 {
            windy.step(1.0 / 60.0, &skins, None, &cfg_wind);
        }
        assert!(windy.x[7][1] > 0.04, "expected +Y wind deflection, tip={:?}", windy.x[7]);

        // 3. Underwater buoyancy lifts tip above dry gravity drape
        let mut uw = HairSim::new(&g, g.points.clone(), g.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], None, None, false).unwrap();
        let cfg_uw = HairSimConfig {
            context: HairContextKind::UnderWater,
            setup: HairContextKind::UnderWater.default_setup(),
            ..Default::default()
        };
        for _ in 0..90 {
            uw.step(1.0 / 60.0, &skins, None, &cfg_uw);
        }
        assert!(uw.x[7][2] > dry.x[7][2] + 0.08, "expected underwater buoyancy {} > {}", uw.x[7][2], dry.x[7][2]);
    }

    #[test]
    fn live_moving_capsule_collider_pushes_strands_out() {
        let g = test_groom(8, 40.0);
        let rig = LiveBoundRig {
            pieces: vec![BoneBoundPiece {
                joint: 0,
                bind_world: Mat4::from_translation(Vec3::new(0.10, 0.0, 0.90)).to_cols_array(),
                kind: 1,
                length: 0.0,
                r_pos: 0.08,
                r_neg: 0.08,
                bbox: [[0.0; 3]; 2],
            }],
        };
        let bind_skins = [Mat4::IDENTITY];
        let bind_col = rig.evaluate(&bind_skins);
        let mut sim = HairSim::new(&g, g.points.clone(), g.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], Some(&bind_col), None, false).unwrap();
        let cfg = HairSimConfig::default();
        // Move the collider +5cm up on frame updates and confirm hair stays outside it
        let moved_skins = [Mat4::from_translation(Vec3::new(0.0, 0.0, 0.05))];
        let live_col = rig.evaluate(&moved_skins);
        for _ in 0..60 {
            sim.step(1.0 / 60.0, &moved_skins, Some(&live_col), &cfg);
        }
        for j in 1..8 {
            let d = live_col.dist(sim.x[j]);
            assert!(d >= -0.005, "strand point {j} penetrated moving capsule: d={d}");
        }
    }

    #[test]
    fn coat_deformer_preserves_offsets_and_converts_to_yup() {
        let g = test_groom(4, 20.0);
        let coat = Coat {
            k: 4,
            points: g.points.iter().map(|p| [p[0], p[1] + 0.01, p[2]]).collect(),
            guides: vec![([0, 0, 0], [1.0, 0.0, 0.0])],
            normals: vec![[0.0, 0.0, 1.0]],
            variants: vec![0],
            clumps: vec![0],
            stored: 1,
        };
        let deform = CoatDeformer::from_coat(&coat, &g.points);
        let mut sim = HairSim::new(&g, g.points.clone(), g.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], None, None, false).unwrap();
        // Translate guide +0.2 in RAGE +Z -> glTF +Y
        for p in &mut sim.x {
            p[2] += 0.2;
        }
        let mut out = vec![([0.0; 3], [0.0; 3], [0.0; 3]); 4];
        sim.deform_coat_centrelines(&deform, &mut out);
        // RAGE (0.0, 0.01, 1.2) -> glTF Y-up (0.0, 1.2, -0.01)
        assert!((out[0].0[0] - 0.0).abs() < 1e-5);
        assert!((out[0].0[1] - 1.2).abs() < 1e-5);
        assert!((out[0].0[2] + 0.01).abs() < 1e-5);
        // Tangent points along +X
        assert!(out[1].1[0] > 0.99);
    }

    #[test]
    fn for_groom_prefers_exact_groom_context_preset_over_generic_default() {
        let bob_h = crate::meta7a::joaat("bob_straight");
        let tables = serde_json::json!({
            "context_setups": {
                "Default_Wet_Standard": { "LinearDensity": [1.5, 0.0] },
                "Default_Wet_Short": { "LinearDensity": [1.22, 0.0] }
            },
            "context_presets": {
                "Bob_Straight": {
                    "hash": format!("{bob_h:08x}"),
                    "contexts": ["Default_Wet_Short", "Default_NoChange", "Default_NoChange", "Default_NoChange", "Default_NoChange", "Default_NoChange"]
                }
            }
        });
        let base = HairSimConfig { context: HairContextKind::Wet, ..Default::default() };
        let exact = base.for_groom(Some(&tables), bob_h, false);
        assert!((exact.setup.linear_density.mul - 1.22).abs() < 1e-5);
        let fallback = base.for_groom(Some(&tables), 0, false);
        assert!((fallback.setup.linear_density.mul - 1.5).abs() < 1e-5);
    }

    #[test]
    fn wet_tightens_clumps_and_messy_adds_bounded_curl_frizz_with_pinned_roots() {
        let g = test_groom(6, 20.0);
        // Two clumped strands symmetrically spread +/-2 cm in Y around their shared clump centre.
        let mut pts = Vec::with_capacity(12);
        for side in [-1.0f32, 1.0] {
            for j in 0..6 {
                let p = g.points[j];
                let spread = 0.02 * (j as f32 / 5.0);
                pts.push([p[0], p[1] + side * spread, p[2]]);
            }
        }
        let coat = Coat {
            k: 6,
            points: pts,
            guides: vec![([0, 0, 0], [1.0, 0.0, 0.0]); 2],
            normals: vec![[0.0, 0.0, 1.0]; 2],
            variants: vec![0; 2],
            clumps: vec![7, 7],
            stored: 2,
        };
        let deform = CoatDeformer::from_coat(&coat, &g.points);
        let sim = HairSim::new(&g, g.points.clone(), g.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], None, None, false).unwrap();

        let mut dry = vec![([0.0; 3], [0.0; 3], [0.0; 3]); 12];
        let mut wet = vec![([0.0; 3], [0.0; 3], [0.0; 3]); 12];
        let mut messy = vec![([0.0; 3], [0.0; 3], [0.0; 3]); 12];
        sim.deform_coat_centrelines_styled(&deform, &HairContextKind::Dry.default_setup(), &mut dry);
        sim.deform_coat_centrelines_styled(&deform, &HairContextKind::Wet.default_setup(), &mut wet);
        sim.deform_coat_centrelines_styled(&deform, &HairContextKind::Messy.default_setup(), &mut messy);

        // Roots stay strictly pinned in all contexts.
        assert_eq!(dry[0].0, wet[0].0);
        assert_eq!(dry[6].0, wet[6].0);
        assert_eq!(dry[0].0, messy[0].0);
        assert_eq!(dry[6].0, messy[6].0);

        // Wet pinches the two clumped tips strictly closer together than Dry.
        let tip_sep = |v: &[([f32; 3], [f32; 3], [f32; 3])]| Vec3::from(v[5].0).distance(Vec3::from(v[11].0));
        assert!(tip_sep(&wet) < tip_sep(&dry) * 0.4, "wet={} dry={}", tip_sep(&wet), tip_sep(&dry));

        // Messy perturbs tip positions away from Dry while remaining bounded.
        let messy_delta = Vec3::from(messy[5].0).distance(Vec3::from(dry[5].0));
        assert!(messy_delta > 0.002 && messy_delta < 0.06, "messy_delta={messy_delta}");
    }

    #[test]
    fn bound_modifier_scales_and_translates_live_colliders() {
        let rig = LiveBoundRig {
            pieces: vec![BoneBoundPiece {
                joint: 0,
                bind_world: Mat4::IDENTITY.to_cols_array(),
                kind: 0,
                length: 0.2,
                r_pos: 0.1,
                r_neg: 0.1,
                bbox: [[0.0; 3]; 2],
            }],
        };
        let base = rig.evaluate(&[Mat4::IDENTITY]);
        let mod_col = rig.evaluate_with_modifier(
            &[Mat4::IDENTITY],
            Some(HairBoundModifier { scale_modifier: 1.2, translation_offset: [0.05, 0.0, 0.0] }),
        );
        // Point at (0.16, 0, 0) is outside base (r=0.1 -> d=+0.06) and inside shifted/scaled (center x=0.05, r=0.12 -> d=-0.01)
        assert!(base.dist([0.16, 0.0, 0.0]) > 0.05);
        assert!(mod_col.dist([0.16, 0.0, 0.0]) < 0.0);
    }

    #[test]
    fn turntable_rotation_flares_strands_outward_and_trails_opposite_spin() {
        // Vertical hanging strand offset at x = 0.15 m from the Z rotation axis
        let mut g = test_groom(6, 20.0);
        for j in 0..6 {
            g.points[j] = [0.15, 0.0, 1.5 - j as f32 * 0.03];
        }
        let mut sim = HairSim::new(&g, g.points.clone(), g.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], None, None, false).unwrap();
        let spin_cfg = HairSimConfig {
            turntable_yaw_rate: 6.0, // +Z CCW spin -> centrifugal pushes +X, Euler/Coriolis/air trail -Y
            turntable_pivot: [0.0, 0.0, 0.0],
            ..Default::default()
        };
        // Spin-up whip: immediately trails opposite +Z spin (-Y)
        for _ in 0..4 {
            assert!(sim.step(1.0 / 60.0, &[Mat4::IDENTITY], None, &spin_cfg));
        }
        assert!(sim.x[5][1] < -0.005, "expected spin-up tangential trail (-Y), got tip={:?}", sim.x[5]);
        // Settled steady spin: flares outward (+X) under centrifugal force and trails (-Y) in relative airflow
        for _ in 0..180 {
            assert!(sim.step(1.0 / 60.0, &[Mat4::IDENTITY], None, &spin_cfg));
        }
        let tip = sim.x[5];
        assert!(tip[0] > 0.17, "expected steady outward centrifugal flare (+X), got tip={tip:?}");
        assert!(tip[1] < -0.0005, "expected steady tangential air-drag trail (-Y), got tip={tip:?}");
    }

    #[test]
    fn live_surface_collider_keeps_simulated_strands_outside_garment_surface() {
        use crate::groom::Surface;
        // Horizontal strand that would droop below z = 0.99 into a horizontal shoulder plane at z = 0.995
        let g = test_groom(5, 40.0);
        let mut pts = Vec::new();
        let mut nrms = Vec::new();
        for ix in -4..=8 {
            for iy in -3..=3 {
                pts.push([ix as f32 * 0.02, iy as f32 * 0.02, 0.995]);
                nrms.push([0.0, 0.0, 1.0]);
            }
        }
        let col = Colliders::shapes(vec![]).with_surface(Surface::new(&[(pts, nrms)]));
        let mut sim = HairSim::new(&g, g.points.clone(), g.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], None, None, false).unwrap();
        let cfg = HairSimConfig::default();
        for _ in 0..30 {
            sim.step(1.0 / 60.0, &[Mat4::IDENTITY], Some(&col), &cfg);
        }
        for j in 1..5 {
            assert!(sim.x[j][2] >= 0.995, "point {j} penetrated shoulder surface: {:?}", sim.x[j]);
        }
    }

    #[test]
    fn coiled_guides_preserve_shape_more_stiffly_than_straight_guides() {
        let straight = test_groom(8, 25.0);
        let mut coiled = test_groom(8, 25.0);
        // Tight helical/braided guide (~45 deg turn per segment)
        for j in 0..8 {
            let ang = j as f32 * 0.9;
            coiled.points[j] = [0.015 * ang.cos(), 0.015 * ang.sin(), 1.0 - j as f32 * 0.022];
        }
        let s_straight = HairSim::new(&straight, straight.points.clone(), straight.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], None, None, false).unwrap();
        let s_coiled = HairSim::new(&coiled, coiled.points.clone(), coiled.points.clone(), vec![([0; 4], [1.0, 0.0, 0.0, 0.0])], None, None, false).unwrap();
        assert!((s_straight.coil_stiffness[0] - 1.0).abs() < 1e-6);
        assert!(s_coiled.coil_stiffness[0] > 1.5, "expected coil stiffness boost, got {}", s_coiled.coil_stiffness[0]);
    }

    #[test]
    fn shaped_coat_deformer_handles_coat_k_greater_than_guide_k() {
        use crate::groom::{Coat, Style};
        // 3 guides with k=4 points per strand, shaped by a 12-step zigzag braid style (coat.k=12 > guide_k=4).
        let guide_k = 4usize;
        let l = 0.04f32;
        let mut pts = Vec::new();
        for &(x, y) in &[(0.0f32, 0.0), (0.02, 0.0), (0.0, 0.02)] {
            for j in 0..guide_k {
                pts.push([x, y, 1.5 - j as f32 * l]);
            }
        }
        let rest: Vec<f32> = (0..3).flat_map(|_| (0..guide_k).map(|j| if j == 0 { l * (guide_k - 1) as f32 } else { l })).collect();
        let w: Vec<f32> = rest.iter().map(|r| r / 10.0).collect();
        let cs: Vec<f32> = (0..3).flat_map(|_| (0..guide_k).map(|j| if j == 0 { 0.0 } else { 25.0 })).collect();
        let pack = |x: u32, y: u32, z: u32| (x & 1023) | ((y & 1023) << 10) | ((z & 4095) << 20);
        let style_samples: Vec<u32> = (0..12u32).map(|i| pack(if i % 2 == 0 { 1023 } else { 0 }, 512, i * 4095 / 11)).collect();
        let mut head = vec![0u8; 0xC0];
        head[0x50] = 0; // root edge frame
        head[0x54] = 1; // 1 shape per set -> 2 sets = 2 plaits
        let g = Groom {
            tint_weight: 1.0,
            strands: 3,
            points_per_strand: guide_k,
            points: pts.clone(),
            w,
            roots: vec![[0, 1, 2]],
            lengths: vec![l * (guide_k - 1) as f32; 3],
            root_uv: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            bones: vec![],
            skin_bones: vec![],
            skin_weights: vec![],
            root_box: [[0.0; 3]; 2],
            group_box: None,
            tri_counts: vec![[4, 0, 0, 0]],
            width: 0.0004,
            taper: [255; 16],
            pick_steps: vec![],
            seed: 7,
            length_var: [0.0, 1.0],
            head,
            corners: vec![],
            clump_scale: [1.0; 2],
            styles: vec![
                Style { lo: [-0.01, -0.01], hi: [0.01, 0.01], samples: style_samples.clone() },
                Style { lo: [-0.01, -0.01], hi: [0.01, 0.01], samples: style_samples },
            ],
            clump_type: 0,
            guide_tri: vec![],
            twist: vec![[128; 4]; 3],
            style_steps: vec![],
            cull_groups: vec![],
            driver_bones: [0; 4],
            context_preset: 0,
            lod_preset: 0,
            tint_map: 0,
            length_map: 0,
            mat_map: 0,
            limit: Default::default(),
            curl: Default::default(),
            sim: Some(crate::groom::SimData {
                c: cs,
                bend: vec![0.0; 3 * guide_k],
                bend_on: false,
                rest,
                velocity_clamping: 65504.0,
                damping: 0.0,
                leash: vec![],
                leash_e: 0,
            }),
        };
        let coat: Coat = g.coat(1.0);
        assert_eq!(coat.k, 12, "shaped coat must expand to 12 points per strand");
        assert_eq!(coat.guides.len(), 8, "4 base strands x 2 shape sets = 8 plaits");
        let deform = CoatDeformer::from_coat_with_guide_k(&coat, &g.points, g.points_per_strand);
        assert_eq!((deform.k, deform.guide_k), (12, 4));
        let mut sim = HairSim::new(
            &g,
            pts.clone(),
            pts.clone(),
            vec![([0; 4], [1.0, 0.0, 0.0, 0.0]); 3],
            None,
            None,
            false,
        )
        .unwrap();
        // 1. At rest, deform_coat_centrelines must reproduce every shaped coat point accurately (never collapse to 0).
        let mut out = vec![([0.0; 3], [0.0; 3], [0.0; 3]); coat.guides.len() * coat.k];
        sim.deform_coat_centrelines(&deform, &mut out);
        for (idx, (&cp, &(pos, _, _))) in coat.points.iter().zip(&out).enumerate() {
            let exp = rage_to_yup(cp);
            let err = ((pos[0] - exp[0]).powi(2) + (pos[1] - exp[1]).powi(2) + (pos[2] - exp[2]).powi(2)).sqrt();
            assert!(err < 1e-4, "rest point {idx} mismatch: got {pos:?}, expected {exp:?} (err={err})");
        }
        // 2. After stepping with bone translation + styled context (Wind/Wet), all points stay finite and move with bone.
        let shift = Mat4::from_translation(Vec3::new(0.25, 0.0, 0.0));
        for _ in 0..10 {
            sim.step(1.0 / 60.0, &[shift], None, &HairSimConfig::default());
        }
        let mut out_moved = vec![([0.0; 3], [0.0; 3], [0.0; 3]); coat.guides.len() * coat.k];
        let styled = HairContextSetup {
            style_scale: 1.15,
            clump_direction_randomness: crate::hairtables::AffineMod { mul: 1.0, add: 0.1 },
            ..Default::default()
        };
        sim.deform_coat_centrelines_styled(&deform, &styled, &mut out_moved);
        for (idx, &(pos, tan, _)) in out_moved.iter().enumerate() {
            assert!(pos.iter().all(|v| v.is_finite()) && tan.iter().all(|v| v.is_finite()), "non-finite at {idx}");
            assert!(pos[0] > 0.20, "expected shifted +X near 0.25 at pt {idx}, got {pos:?}");
            assert!(pos[1] > 1.25, "expected Y-up height near 1.38..1.50 at pt {idx}, got {pos:?}");
        }
    }
}
