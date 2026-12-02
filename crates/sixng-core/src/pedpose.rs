//! Character manual poses (`PedPose`) and facial expression weight specs,
//! shared between the 3D viewer's Pose / Expression panels and `sixng outfit`
//! GLB/OBJ exports.
//!
//! Angles are in degrees about glTF Y-up model axes (x = character's left,
//! y = up, z = forward). `apply_to_joints` applies the exact same local
//! rotations onto RAGE Z-up `Joint` matrices that the viewer applies in Y-up
//! space, so exported skeletons open in the exact posed silhouette shown in
//! the viewer while keeping `Joint::bind` (and `inverseBindMatrices`) intact.

use crate::gltf::{rage_mat, yup_mat, AnimChannel, AnimPath, Joint, NodeGroup};
use glam::{Mat4, Quat, Vec3};
use std::collections::HashMap;

/// Character pose angles (degrees) about glTF Y-up model axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PedPose {
    /// Per arm (left, right): raise (+ up, - down), swing (+ forward).
    pub arm: [[f32; 2]; 2],
    pub elbow: [f32; 2],
    /// Per leg (left, right): lift (+ forward), spread (+ outward).
    pub leg: [[f32; 2]; 2],
    pub knee: [f32; 2],
    /// Bend forward, twist to the left, lean to the left.
    pub spine: [f32; 3],
    /// Nod down, turn to the left, tilt to the left.
    pub head: [f32; 3],
    /// Per shoulder (left, right), on the collar bone: shrug (+ up),
    /// forward (+ forward).
    pub shoulder: [[f32; 2]; 2],
    /// Per arm: turn of the upper arm and of the forearm about their own
    /// length (+ rolls the thumb forward and down).
    pub arm_twist: [f32; 2],
    pub forearm_twist: [f32; 2],
    /// Per wrist: bend (+ up, the back of the hand towards the forearm),
    /// side (+ forward, towards the thumb).
    pub wrist: [[f32; 2]; 2],
    /// Per leg: turn of the thigh about its own length (+ toes outward).
    pub leg_twist: [f32; 2],
    /// Per ankle: + toes up.
    pub ankle: [f32; 2],
    /// Both eyeballs: look to the character's left (+), look up (+).
    pub eyes: [f32; 2],
}

impl PedPose {
    pub const PRESETS: &'static [&'static str] = &["rest", "arms down", "walk", "sit", "wave"];

    pub fn preset(name: &str) -> Option<PedPose> {
        // the stored pose already holds the arms about 35 degrees down and a little forward
        let down = [-52.0, -12.0];
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "rest" => PedPose::default(),
            "arms down" | "arms_down" | "down" => PedPose { arm: [down, down], elbow: [8.0, 8.0], ..Default::default() },
            "walk" => PedPose {
                arm: [[-52.0, 16.0], [-52.0, -36.0]],
                elbow: [22.0, 12.0],
                leg: [[-18.0, 0.0], [26.0, 0.0]],
                knee: [28.0, 8.0],
                spine: [3.0, 0.0, 0.0],
                ..Default::default()
            },
            "sit" => PedPose {
                arm: [[-48.0, 6.0], [-48.0, 6.0]],
                elbow: [48.0, 48.0],
                leg: [[86.0, 6.0], [86.0, 6.0]],
                knee: [88.0, 88.0],
                ..Default::default()
            },
            "wave" => PedPose { arm: [down, [38.0, 10.0]], elbow: [8.0, 96.0], head: [0.0, -8.0, 0.0], ..Default::default() },
            _ => return None,
        })
    }

    pub fn is_zero(&self) -> bool {
        *self == PedPose::default()
    }

    /// Bone name and rotation in model axes (x to the character's left, y up,
    /// z forward; degrees about x, y, z) for every bone the pose turns.
    pub fn bones(&self) -> Vec<(String, [f32; 3])> {
        let mut v = Vec::new();
        for (i, s) in ["L", "R"].iter().enumerate() {
            // the left arm points along +x, the right along -x
            let sg = if i == 0 { 1.0 } else { -1.0 };
            // a turn about x is a turn about the arm's own length; it is applied first
            v.push((format!("SKEL_{s}_Clavicle"), [0.0, -sg * self.shoulder[i][1], sg * self.shoulder[i][0]]));
            v.push((format!("SKEL_{s}_UpperArm"), [sg * self.arm_twist[i], -sg * self.arm[i][1], sg * self.arm[i][0]]));
            v.push((format!("SKEL_{s}_Forearm"), [sg * self.forearm_twist[i], -sg * self.elbow[i], 0.0]));
            v.push((format!("SKEL_{s}_Hand"), [0.0, -sg * self.wrist[i][1], sg * self.wrist[i][0]]));
            // the leg hangs along -y: a turn about y is a turn about its own length
            v.push((format!("SKEL_{s}_Thigh"), [-self.leg[i][0], sg * self.leg_twist[i], sg * self.leg[i][1]]));
            v.push((format!("SKEL_{s}_Calf"), [self.knee[i], 0.0, 0.0]));
            v.push((format!("SKEL_{s}_Foot"), [-self.ankle[i], 0.0, 0.0]));
            v.push((format!("FB_{s}_Eyeball"), [-self.eyes[1], self.eyes[0], 0.0]));
        }
        for b in ["SKEL_Spine1", "SKEL_Spine2", "SKEL_Spine3", "SKEL_Spine4"] {
            v.push((b.to_string(), [self.spine[0] / 4.0, self.spine[1] / 4.0, -self.spine[2] / 4.0]));
        }
        for b in ["SKEL_Neck1", "SKEL_Head"] {
            v.push((b.to_string(), [self.head[0] / 2.0, self.head[1] / 2.0, -self.head[2] / 2.0]));
        }
        v.retain(|x| x.1 != [0.0; 3]);
        v
    }

    /// Encode as a CLI `--pose` spec: a preset name when exact, else
    /// comma-separated `field=v0[/v1[/v2]]` tokens for every non-zero field.
    pub fn spec(&self) -> String {
        for &name in Self::PRESETS {
            if Self::preset(name).is_some_and(|p| p == *self) {
                return name.to_string();
            }
        }
        let f = |v: f32| {
            let s = format!("{v:.3}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        };
        let mut parts = Vec::new();
        let push = |out: &mut Vec<String>, k: &str, vs: &[f32]| {
            if vs.iter().any(|v| v.abs() > 1e-4) {
                let vals: Vec<String> = vs.iter().map(|&v| f(v)).collect();
                out.push(format!("{k}={}", vals.join("/")));
            }
        };
        push(&mut parts, "arm_l", &self.arm[0]);
        push(&mut parts, "arm_r", &self.arm[1]);
        push(&mut parts, "elbow_l", &[self.elbow[0]]);
        push(&mut parts, "elbow_r", &[self.elbow[1]]);
        push(&mut parts, "leg_l", &self.leg[0]);
        push(&mut parts, "leg_r", &self.leg[1]);
        push(&mut parts, "knee_l", &[self.knee[0]]);
        push(&mut parts, "knee_r", &[self.knee[1]]);
        push(&mut parts, "spine", &self.spine);
        push(&mut parts, "head", &self.head);
        push(&mut parts, "shoulder_l", &self.shoulder[0]);
        push(&mut parts, "shoulder_r", &self.shoulder[1]);
        push(&mut parts, "arm_twist_l", &[self.arm_twist[0]]);
        push(&mut parts, "arm_twist_r", &[self.arm_twist[1]]);
        push(&mut parts, "forearm_twist_l", &[self.forearm_twist[0]]);
        push(&mut parts, "forearm_twist_r", &[self.forearm_twist[1]]);
        push(&mut parts, "wrist_l", &self.wrist[0]);
        push(&mut parts, "wrist_r", &self.wrist[1]);
        push(&mut parts, "leg_twist_l", &[self.leg_twist[0]]);
        push(&mut parts, "leg_twist_r", &[self.leg_twist[1]]);
        push(&mut parts, "ankle_l", &[self.ankle[0]]);
        push(&mut parts, "ankle_r", &[self.ankle[1]]);
        push(&mut parts, "eyes", &self.eyes);
        if parts.is_empty() {
            "rest".to_string()
        } else {
            parts.join(",")
        }
    }

    /// Parse a `--pose` spec: either a preset name (`rest`, `arms down`,
    /// `walk`, `sit`, `wave`) or comma-separated `field=v0[/v1[/v2]]` tokens
    /// (a preset name may appear first, followed by overrides).
    pub fn parse_spec(s: &str) -> Result<PedPose, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(PedPose::default());
        }
        if let Some(p) = Self::preset(trimmed) {
            return Ok(p);
        }
        let mut p = PedPose::default();
        for tok in trimmed.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let Some((k, v)) = tok.split_once('=') else {
                if let Some(pr) = Self::preset(tok) {
                    p = pr;
                    continue;
                }
                return Err(format!("unknown pose preset or token {tok:?} (presets: {})", Self::PRESETS.join(", ")));
            };
            let nums: Vec<f32> = v
                .split('/')
                .map(|x| x.trim().parse::<f32>().map_err(|_| format!("bad pose angle {x:?} in {tok:?}")))
                .collect::<Result<_, _>>()?;
            if nums.iter().any(|x| !x.is_finite()) {
                return Err(format!("non-finite pose angle in {tok:?}"));
            }
            let one = || -> Result<f32, String> {
                if nums.len() == 1 { Ok(nums[0]) } else { Err(format!("{k} expects 1 angle, got {}", nums.len())) }
            };
            let two = || -> Result<[f32; 2], String> {
                if nums.len() == 2 { Ok([nums[0], nums[1]]) } else { Err(format!("{k} expects 2 angles (a/b), got {}", nums.len())) }
            };
            let three = || -> Result<[f32; 3], String> {
                if nums.len() == 3 { Ok([nums[0], nums[1], nums[2]]) } else { Err(format!("{k} expects 3 angles (a/b/c), got {}", nums.len())) }
            };
            match k.trim().to_ascii_lowercase().as_str() {
                "arm_l" => p.arm[0] = two()?,
                "arm_r" => p.arm[1] = two()?,
                "elbow_l" => p.elbow[0] = one()?,
                "elbow_r" => p.elbow[1] = one()?,
                "leg_l" => p.leg[0] = two()?,
                "leg_r" => p.leg[1] = two()?,
                "knee_l" => p.knee[0] = one()?,
                "knee_r" => p.knee[1] = one()?,
                "spine" => p.spine = three()?,
                "head" => p.head = three()?,
                "shoulder_l" => p.shoulder[0] = two()?,
                "shoulder_r" => p.shoulder[1] = two()?,
                "arm_twist_l" => p.arm_twist[0] = one()?,
                "arm_twist_r" => p.arm_twist[1] = one()?,
                "forearm_twist_l" => p.forearm_twist[0] = one()?,
                "forearm_twist_r" => p.forearm_twist[1] = one()?,
                "wrist_l" => p.wrist[0] = two()?,
                "wrist_r" => p.wrist[1] = two()?,
                "leg_twist_l" => p.leg_twist[0] = one()?,
                "leg_twist_r" => p.leg_twist[1] = one()?,
                "ankle_l" => p.ankle[0] = one()?,
                "ankle_r" => p.ankle[1] = one()?,
                "eyes" => p.eyes = two()?,
                other => return Err(format!("unknown pose field {other:?}")),
            }
        }
        Ok(p)
    }

    /// Compute the per-joint Y-up local rotation quaternions (`qw^-1 * r * qw`)
    /// matching the viewer's `model_view` pose pass.
    fn local_turns_yup(&self, joints: &[Joint]) -> HashMap<usize, Quat> {
        let mut turns = HashMap::new();
        for (name, deg) in self.bones() {
            let Some(i) = joints.iter().position(|j| j.name == name) else { continue };
            let bind_yup = Mat4::from_cols_array(&yup_mat(&joints[i].bind));
            let (_, qw, _) = bind_yup.to_scale_rotation_translation();
            let r = Quat::from_rotation_y(deg[1].to_radians())
                * Quat::from_rotation_z(deg[2].to_radians())
                * Quat::from_rotation_x(deg[0].to_radians());
            let q = (qw.inverse() * r * qw).normalize();
            turns.entry(i).and_modify(|prev: &mut Quat| *prev = (*prev * q).normalize()).or_insert(q);
        }
        turns
    }

    /// Apply this pose to a RAGE Z-up skeleton's rest `Joint::pose` matrices,
    /// propagating child transforms down the hierarchy while leaving
    /// `Joint::bind` (and `inverseBindMatrices`) untouched. Returns the number
    /// of posed joints turned.
    pub fn apply_to_joints(&self, joints: &mut [Joint]) -> usize {
        if self.is_zero() || joints.is_empty() {
            return 0;
        }
        let turns = self.local_turns_yup(joints);
        if turns.is_empty() {
            return 0;
        }
        let n = joints.len();
        let poses_yup: Vec<Mat4> = joints.iter().map(|j| Mat4::from_cols_array(&yup_mat(j.pose.as_ref().unwrap_or(&j.bind)))).collect();
        let mut locals: Vec<Mat4> = Vec::with_capacity(n);
        for i in 0..n {
            let mut loc = match joints[i].parent.filter(|&p| p < n && p != i) {
                Some(p) => poses_yup[p].inverse() * poses_yup[i],
                None => poses_yup[i],
            };
            if let Some(&q) = turns.get(&i) {
                loc *= Mat4::from_quat(q);
            }
            locals.push(loc);
        }
        let mut world: Vec<Option<Mat4>> = vec![None; n];
        fn resolve(i: usize, joints: &[Joint], locals: &[Mat4], world: &mut [Option<Mat4>], depth: usize) -> Mat4 {
            if let Some(m) = world[i] {
                return m;
            }
            let m = match joints[i].parent.filter(|&p| p < joints.len() && p != i && depth < 128) {
                Some(p) => resolve(p, joints, locals, world, depth + 1) * locals[i],
                None => locals[i],
            };
            world[i] = Some(m);
            m
        }
        for i in 0..n {
            let w = resolve(i, joints, &locals, &mut world, 0);
            joints[i].pose = Some(rage_mat(&w.to_cols_array()));
        }
        turns.len()
    }

    /// Compose this pose on top of animation clip rotation channels (matching
    /// the viewer's "The Pose angles are added on top" behaviour).
    pub fn apply_to_channels(&self, joints: &[Joint], channels: &mut [AnimChannel]) {
        if self.is_zero() {
            return;
        }
        let turns = self.local_turns_yup(joints);
        if turns.is_empty() {
            return;
        }
        for ch in channels.iter_mut() {
            if ch.path != AnimPath::Rotation {
                continue;
            }
            let Some(&q_yup) = turns.get(&ch.joint) else { continue };
            // Convert Y-up quaternion (x, y, z, w) -> RAGE Z-up (x, -z, y, w).
            let q_rage = Quat::from_xyzw(q_yup.x, -q_yup.z, q_yup.y, q_yup.w);
            for v in &mut ch.values {
                let cur = Quat::from_xyzw(v[0], v[1], v[2], v[3]);
                let out = (cur * q_rage).normalize();
                *v = [out.x, out.y, out.z, out.w];
            }
        }
    }
}

/// Parse `--expr` facial expression morph weights: `name=value,name2=value2`.
pub fn parse_expr_spec(s: &str) -> Result<Vec<(String, f32)>, String> {
    let mut out = Vec::new();
    for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let (k, v) = tok.split_once('=').ok_or_else(|| format!("--expr wants name=value, got {tok:?}"))?;
        let name = k.trim();
        if name.is_empty() {
            return Err(format!("empty expression name in {tok:?}"));
        }
        let val: f32 = v.trim().parse().map_err(|_| format!("bad expression weight {v:?} in {tok:?}"))?;
        if !val.is_finite() {
            return Err(format!("non-finite expression weight in {tok:?}"));
        }
        out.push((name.to_string(), val));
    }
    Ok(out)
}

/// Encode non-zero facial expression weights as a `--expr` spec.
pub fn format_expr_spec(expr: &[(String, f32)]) -> String {
    expr.iter()
        .filter(|(_, w)| w.is_finite() && w.abs() > 1e-4)
        .map(|(k, w)| {
            let s = format!("{w:.4}");
            let s = s.trim_end_matches('0').trim_end_matches('.');
            format!("{k}={s}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Bake morph-target expression weights directly into primitive vertex
/// positions (and face-averaged normals), for formats without morph targets
/// such as Wavefront `.obj`.
pub fn bake_expr_into_groups(groups: &mut [NodeGroup], expr: &[(String, f32)]) -> usize {
    if expr.is_empty() {
        return 0;
    }
    let mut active_prims = 0usize;
    for g in groups.iter_mut() {
        for p in &mut g.prims {
            let matched: Vec<(&[[f32; 3]], f32)> = p
                .morphs
                .iter()
                .filter(|m| m.1.len() == p.positions.len())
                .filter_map(|m| {
                    let w = expr
                        .iter()
                        .rev()
                        .find(|(k, _)| crate::facegraph::morph_name_matches(k, &m.0))
                        .map(|(_, w)| *w)?;
                    (w.is_finite() && w.abs() > 1e-5).then_some((m.1.as_slice(), w))
                })
                .collect();
            if matched.is_empty() {
                continue;
            }
            active_prims += 1;
            let orig_pos = p.positions.clone();
            for (deltas, w) in &matched {
                for (pos, d) in p.positions.iter_mut().zip(*deltas) {
                    pos[0] += w * d[0];
                    pos[1] += w * d[1];
                    pos[2] += w * d[2];
                }
            }
            if let Some(nrms) = &mut p.normals {
                if nrms.len() == p.positions.len() {
                    let face_nrms = |vs: &[[f32; 3]]| -> Vec<Vec3> {
                        let mut acc = vec![Vec3::ZERO; vs.len()];
                        for t in p.indices.chunks_exact(3) {
                            let [a, b, c] = [t[0] as usize, t[1] as usize, t[2] as usize];
                            if a.max(b).max(c) >= vs.len() {
                                continue;
                            }
                            let (pa, pb, pc) = (Vec3::from(vs[a]), Vec3::from(vs[b]), Vec3::from(vs[c]));
                            let n = (pb - pa).cross(pc - pa);
                            acc[a] += n;
                            acc[b] += n;
                            acc[c] += n;
                        }
                        acc.into_iter().map(|n| n.normalize_or_zero()).collect()
                    };
                    let (n0, n1) = (face_nrms(&orig_pos), face_nrms(&p.positions));
                    for ((nrm, a), b) in nrms.iter_mut().zip(n0).zip(n1) {
                        let n = (Vec3::from(*nrm) + b - a).normalize_or_zero();
                        if n != Vec3::ZERO {
                            *nrm = n.into();
                        }
                    }
                }
            }
        }
    }
    active_prims
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_and_custom_specs_round_trip() {
        for &name in PedPose::PRESETS {
            let p = PedPose::preset(name).unwrap();
            assert_eq!(p.spec(), name);
            assert_eq!(PedPose::parse_spec(&p.spec()).unwrap(), p);
        }
        let custom = PedPose {
            arm: [[-40.0, 12.5], [-10.0, 0.0]],
            elbow: [25.0, 0.0],
            head: [5.0, -15.0, 2.0],
            eyes: [10.0, -5.0],
            ..Default::default()
        };
        let spec = custom.spec();
        assert_eq!(PedPose::parse_spec(&spec).unwrap(), custom);
        // Preset + override syntax
        let mut want = PedPose::preset("walk").unwrap();
        want.head = [0.0, 20.0, 0.0];
        assert_eq!(PedPose::parse_spec("walk,head=0/20/0").unwrap(), want);
    }

    #[test]
    fn apply_to_joints_matches_viewer_yup_rotation_and_propagates_to_children() {
        // Build a 3-bone chain in RAGE Z-up: Root -> SKEL_L_UpperArm (rotated 90 deg) -> SKEL_L_Forearm
        let root_bind = Mat4::IDENTITY.to_cols_array();
        let arm_bind = (Mat4::from_translation(Vec3::new(0.2, 0.0, 1.4)) * Mat4::from_rotation_z(0.5)).to_cols_array();
        let forearm_bind = (Mat4::from_cols_array(&arm_bind) * Mat4::from_translation(Vec3::new(0.3, 0.0, 0.0))).to_cols_array();
        let mut joints = vec![
            Joint { name: "SKEL_ROOT".into(), parent: None, bind: root_bind, pose: None },
            Joint { name: "SKEL_L_UpperArm".into(), parent: Some(0), bind: arm_bind, pose: None },
            Joint { name: "SKEL_L_Forearm".into(), parent: Some(1), bind: forearm_bind, pose: None },
        ];
        let pose = PedPose { arm: [[-45.0, 15.0], [0.0, 0.0]], elbow: [30.0, 0.0], ..Default::default() };
        let turned = pose.apply_to_joints(&mut joints);
        assert_eq!(turned, 2);

        // Compare against direct viewer Y-up math (`model_view.rs` lines 4543-4550)
        let bind1_y = Mat4::from_cols_array(&yup_mat(&arm_bind));
        let bind2_y = Mat4::from_cols_array(&yup_mat(&forearm_bind));
        let loc1_y = bind1_y;
        let loc2_y = bind1_y.inverse() * bind2_y;
        let (_, qw1, _) = bind1_y.to_scale_rotation_translation();
        let (_, qw2, _) = bind2_y.to_scale_rotation_translation();
        let r1 = Quat::from_rotation_y((-15.0f32).to_radians()) * Quat::from_rotation_z((-45.0f32).to_radians());
        let r2 = Quat::from_rotation_y((-30.0f32).to_radians());
        let want1_y = loc1_y * Mat4::from_quat(qw1.inverse() * r1 * qw1);
        let want2_y = want1_y * loc2_y * Mat4::from_quat(qw2.inverse() * r2 * qw2);

        let got1_y = Mat4::from_cols_array(&yup_mat(joints[1].pose.as_ref().unwrap()));
        let got2_y = Mat4::from_cols_array(&yup_mat(joints[2].pose.as_ref().unwrap()));
        for k in 0..16 {
            assert!((got1_y.to_cols_array()[k] - want1_y.to_cols_array()[k]).abs() < 1e-5, "arm mismatch at {k}");
            assert!((got2_y.to_cols_array()[k] - want2_y.to_cols_array()[k]).abs() < 1e-5, "forearm mismatch at {k}");
        }
        // Bind poses stay completely untouched
        assert_eq!(joints[1].bind, arm_bind);
        assert_eq!(joints[2].bind, forearm_bind);
    }

    #[test]
    fn expr_spec_round_trips_and_bakes_into_groups() {
        let expr = vec![("face_039".into(), 0.75), ("face_012".into(), 0.0), ("face_004".into(), 1.0)];
        let spec = format_expr_spec(&expr);
        assert_eq!(spec, "face_039=0.75,face_004=1");
        let parsed = parse_expr_spec(&spec).unwrap();
        assert_eq!(parsed, vec![("face_039".into(), 0.75), ("face_004".into(), 1.0)]);

        let mut groups = vec![NodeGroup {
            name: "head".into(),
            prims: vec![crate::gltf::TriPrim {
                name: "head_0".into(),
                positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                normals: Some(vec![[0.0, 0.0, 1.0]; 3]),
                tangents: None,
                uvs: vec![],
                colors: None,
                colors1: None,
                regions: None,
                tint: None,
                indices: vec![0, 1, 2],
                material: None,
                joints: None,
                weights: None,
                joints1: None,
                weights1: None,
                morphs: vec![("face_039_jaw_open".into(), vec![[0.0, 0.0, 0.2], [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]])],
            }],
        }];
        assert_eq!(bake_expr_into_groups(&mut groups, &parsed), 1);
        assert!((groups[0].prims[0].positions[0][2] - 0.15).abs() < 1e-6);
    }
}
