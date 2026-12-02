//! Facial control names.
//!
//! Facial clips animate the face through tracks of kind
//! [`FACIAL_TRANSLATION`] (joaat `facialtranslation`, raw value type 4 for 1-D
//! float controls and raw value type 3 `Vector2` for 2-D controls); the track
//! id is the joaat of the control's name. The names are not stored anywhere in
//! the game files: they were recovered by matching joaat hashes of FACS-style
//! word combinations (`face_[l_|r_]<region>_<action>`) against the 91 ids
//! human facial clips use. Every left/right name also has its mirror, which is
//! a check on each find. 90 of the 91 ids are named (100% of the controls read
//! by the human face/mouth rigs and head `ComputeScheme`s); only 1 clip-only
//! 2-D id remains unnamed and shows as hex (`9b4f936f`).
//!
//! The face and mouth rigs in `anim.facerigdict` (`Mouth_Shapes_Male`,
//! `LOD0_Face_Shapes_Male`/`Female`, `LOD3_Face_Shapes_Male`/`Female`) read
//! these controls as pseudo-bone channels (channel types 4 and 5: a control's
//! first axis and, for 2-D `Vector2` controls such as `face_jaw`, `face_mouth`,
//! `face_tongue_root`, `face_tongueaim`, and `face_tongue00`..`face_tongue03`,
//! its second axis) to pose the tongue, ear-canal, and facial retargeting
//! bones.
//!
//! The head expression network (see [`crate::facegraph`]) is driven from
//! these controls via each head's pipeline PSO (`051c6b17`), which pairs a
//! `ComputeScheme` (resource type 99, mapping control hashes to flat input
//! indices) with a `Formula` `ComputeGraph` (`op 0x4e`, evaluating the
//! non-linear corrective expressions and clamping them to `[0, 1]`) whose
//! outputs feed the linear head blendshape network 1-to-1.

/// joaat("facialtranslation"): the track kind of facial control values.
pub const FACIAL_TRANSLATION: u32 = 0x364d3bdb;
/// joaat("bonetranslation"): bone translation track kind in `ComputeScheme`.
pub const BONE_TRANSLATION: u32 = 0xf791_a95f;
/// joaat("bonerotation"): bone rotation track kind in `ComputeScheme`.
pub const BONE_ROTATION: u32 = 0x98e1_750c;
/// joaat("bonescale"): bone scale track kind in `ComputeScheme`.
pub const BONE_SCALE: u32 = 0x7aaa_9f60;

/// The recovered control names, sorted.
pub const NAMES: &[&str] = &[
    "face_jaw",
    "face_jaw_forwardback",
    "face_l_brow_in",
    "face_l_cheek_raiser",
    "face_l_eye",
    "face_l_eye_squint",
    "face_l_eyelid",
    "face_l_eyepupil",
    "face_l_innerbrow_raiserlowerer",
    "face_l_lipcorner_depressor",
    "face_l_lipcorner_dimpler",
    "face_l_lipcorner_puller",
    "face_l_lipcorner_sharppuller",
    "face_l_lipcorner_stretcher",
    "face_l_lowerlip_depressor",
    "face_l_lowerlip_funnel",
    "face_l_lowerlip_press",
    "face_l_lowerlip_pucker",
    "face_l_lowerlip_suck",
    "face_l_lowerlip_suckblow",
    "face_l_lowerlip_tightener",
    "face_l_lowerlip_together_part",
    "face_l_lowerlipchin_raiser",
    "face_l_mouth_suckpuff",
    "face_l_nasolabial_crease",
    "face_l_neck_stretcher",
    "face_l_nose_dilatorcompressor",
    "face_l_nose_wrinkler",
    "face_l_outerbrow_raiser",
    "face_l_upperlip_funnel",
    "face_l_upperlip_press",
    "face_l_upperlip_pucker",
    "face_l_upperlip_raiser",
    "face_l_upperlip_suck",
    "face_l_upperlip_suckblow",
    "face_l_upperlip_tightener",
    "face_l_upperlip_together_part",
    "face_l_upperlipchin_raiser",
    "face_mouth",
    "face_neck_swallow",
    "face_r_brow_in",
    "face_r_cheek_raiser",
    "face_r_eye",
    "face_r_eye_squint",
    "face_r_eyelid",
    "face_r_eyepupil",
    "face_r_innerbrow_raiserlowerer",
    "face_r_lipcorner_depressor",
    "face_r_lipcorner_dimpler",
    "face_r_lipcorner_puller",
    "face_r_lipcorner_sharppuller",
    "face_r_lipcorner_stretcher",
    "face_r_lowerlip_depressor",
    "face_r_lowerlip_funnel",
    "face_r_lowerlip_press",
    "face_r_lowerlip_pucker",
    "face_r_lowerlip_suck",
    "face_r_lowerlip_suckblow",
    "face_r_lowerlip_tightener",
    "face_r_lowerlip_together_part",
    "face_r_lowerlipchin_raiser",
    "face_r_mouth_suckpuff",
    "face_r_nasolabial_crease",
    "face_r_neck_stretcher",
    "face_r_nose_dilatorcompressor",
    "face_r_nose_wrinkler",
    "face_r_outerbrow_raiser",
    "face_r_upperlip_funnel",
    "face_r_upperlip_press",
    "face_r_upperlip_pucker",
    "face_r_upperlip_raiser",
    "face_r_upperlip_suck",
    "face_r_upperlip_suckblow",
    "face_r_upperlip_tightener",
    "face_r_upperlip_together_part",
    "face_r_upperlipchin_raiser",
    "face_tongue00",
    "face_tongue01",
    "face_tongue02",
    "face_tongue03",
    "face_tongue_root",
    "face_tongueaim",
    "face_tongueextension",
    "face_tonguefold",
    "face_tonguepress",
    "face_tonguethickness",
    "face_tonguethicknesstip",
    "face_tonguetipcurl",
    "face_tonguetwist",
    "face_tonguewidth",
];

/// Recovered animal facial control names (`CTRL_{C,L,R}_*`, sorted),
/// matching the FACS-style rig controls used by the 16 animal expression
/// `ComputeScheme`s and `face@face_creatures@*` clip dictionaries.
pub const ANIMAL_NAMES: &[&str] = &[
    "CTRL_C_jaw",
    "CTRL_C_jaw_clench",
    "CTRL_C_jaw_fwdBack",
    "CTRL_C_mouth",
    "CTRL_C_neck_swallow",
    "CTRL_C_tongue",
    "CTRL_C_tongue_inOut",
    "CTRL_C_tongue_narrowWide",
    "CTRL_C_tongue_press",
    "CTRL_C_tongue_roll",
    "CTRL_L_brow_down",
    "CTRL_L_brow_lateral",
    "CTRL_L_brow_raiseIn",
    "CTRL_L_brow_raiseOut",
    "CTRL_L_ear",
    "CTRL_L_ear_up",
    "CTRL_L_eye_blink",
    "CTRL_L_eye_cheekRaise",
    "CTRL_L_eye_pupil",
    "CTRL_L_eye_squeeze",
    "CTRL_L_eye_squintInner",
    "CTRL_L_jaw_chinCompress",
    "CTRL_L_mouth_corner",
    "CTRL_L_mouth_cornerDepress",
    "CTRL_L_mouth_cornerPull",
    "CTRL_L_mouth_dimple",
    "CTRL_L_mouth_funnelD",
    "CTRL_L_mouth_funnelU",
    "CTRL_L_mouth_lipBiteD",
    "CTRL_L_mouth_lipBiteU",
    "CTRL_L_mouth_lipsBlow",
    "CTRL_L_mouth_lipsPressU",
    "CTRL_L_mouth_lipsRollD",
    "CTRL_L_mouth_lipsRollU",
    "CTRL_L_mouth_lipsTogetherD",
    "CTRL_L_mouth_lipsTogetherU",
    "CTRL_L_mouth_lowerLipDepress",
    "CTRL_L_mouth_pressD",
    "CTRL_L_mouth_pressU",
    "CTRL_L_mouth_sharpCornerPull",
    "CTRL_L_mouth_stretch",
    "CTRL_L_mouth_upperLip",
    "CTRL_L_mouth_upperLipRaise",
    "CTRL_L_nose",
    "CTRL_L_nose_nasolabialDeepen",
    "CTRL_R_brow_down",
    "CTRL_R_brow_lateral",
    "CTRL_R_brow_raiseIn",
    "CTRL_R_brow_raiseOut",
    "CTRL_R_ear",
    "CTRL_R_ear_up",
    "CTRL_R_eye_blink",
    "CTRL_R_eye_cheekRaise",
    "CTRL_R_eye_pupil",
    "CTRL_R_eye_squeeze",
    "CTRL_R_eye_squintInner",
    "CTRL_R_jaw_chinCompress",
    "CTRL_R_mouth_corner",
    "CTRL_R_mouth_cornerDepress",
    "CTRL_R_mouth_cornerPull",
    "CTRL_R_mouth_dimple",
    "CTRL_R_mouth_funnelD",
    "CTRL_R_mouth_funnelU",
    "CTRL_R_mouth_lipBiteD",
    "CTRL_R_mouth_lipBiteU",
    "CTRL_R_mouth_lipsBlow",
    "CTRL_R_mouth_lipsPressU",
    "CTRL_R_mouth_lipsRollD",
    "CTRL_R_mouth_lipsRollU",
    "CTRL_R_mouth_lipsTogetherD",
    "CTRL_R_mouth_lipsTogetherU",
    "CTRL_R_mouth_lowerLipDepress",
    "CTRL_R_mouth_pressD",
    "CTRL_R_mouth_pressU",
    "CTRL_R_mouth_sharpCornerPull",
    "CTRL_R_mouth_stretch",
    "CTRL_R_mouth_upperLip",
    "CTRL_R_mouth_upperLipRaise",
    "CTRL_R_nose",
    "CTRL_R_nose_nasolabialDeepen",
];

/// The name of a facial control id, when it is known.
pub fn name(id: u32) -> Option<&'static str> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static BY_ID: OnceLock<HashMap<u32, &'static str>> = OnceLock::new();
    BY_ID
        .get_or_init(|| NAMES.iter().chain(ANIMAL_NAMES).map(|n| (crate::meta7a::joaat(n), *n)).collect())
        .get(&id)
        .copied()
}

/// The name of a facial control id, or its hash in hex.
pub fn label(id: u32) -> String {
    name(id).map_or_else(|| format!("{id:08x}"), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_ids() {
        // ids as the facial clips store them
        assert_eq!(name(0xffa72c3e), Some("face_jaw"));
        assert_eq!(name(0xee13ea8b), Some("face_mouth"));
        assert_eq!(name(0x56833078), Some("face_l_lowerlip_depressor"));
        assert_eq!(name(0x960e1ee5), Some("face_tongueextension"));
        assert_eq!(name(0x2e37b26c), Some("face_tonguethicknesstip"));
        assert_eq!(name(0x0375a088), Some("face_tongue00"));
        assert_eq!(name(0xd23b3e14), Some("face_tongue01"));
        assert_eq!(name(0xc0e59b69), Some("face_tongue02"));
        assert_eq!(name(0x57a248c8), Some("face_tongue03"));
        assert_eq!(name(0xe578236f), Some("face_l_nasolabial_crease"));
        assert_eq!(name(0x288904be), Some("face_r_nasolabial_crease"));
        assert_eq!(name(0xaa766440), Some("face_l_eyepupil"));
        assert_eq!(name(0xe1f018f0), Some("face_r_eyepupil"));
        assert_eq!(name(0xdaa5fd3f), Some("face_l_lipcorner_sharppuller"));
        assert_eq!(name(0x922d157a), Some("face_r_lipcorner_sharppuller"));
        assert_eq!(name(0x9b4f936f), None);
        assert_eq!(label(0x9b4f936f), "9b4f936f");
        assert_eq!(crate::meta7a::joaat("facialtranslation"), FACIAL_TRANSLATION);
    }

    #[test]
    fn sides_mirror() {
        assert_eq!(NAMES.len(), 90);
        assert!(NAMES.windows(2).all(|w| w[0] < w[1]), "NAMES must stay sorted");
        for n in NAMES {
            let m = if let Some(r) = n.strip_prefix("face_l_") { format!("face_r_{r}") } else if let Some(r) = n.strip_prefix("face_r_") { format!("face_l_{r}") } else { continue };
            assert!(NAMES.contains(&m.as_str()), "{n} has no mirror");
        }
    }

    #[test]
    fn animal_sides_mirror() {
        assert_eq!(ANIMAL_NAMES.len(), 80);
        assert!(ANIMAL_NAMES.windows(2).all(|w| w[0] < w[1]), "ANIMAL_NAMES must stay sorted");
        assert_eq!(name(0x35d3_0237), Some("CTRL_C_jaw"));
        assert_eq!(name(0xced2_05d3), Some("CTRL_L_ear"));
        assert_eq!(name(0xab4d_e832), Some("CTRL_R_ear"));
        assert_eq!(crate::meta7a::joaat("bonetranslation"), BONE_TRANSLATION);
        assert_eq!(crate::meta7a::joaat("bonerotation"), BONE_ROTATION);
        assert_eq!(crate::meta7a::joaat("bonescale"), BONE_SCALE);
        for n in ANIMAL_NAMES {
            let m = if let Some(r) = n.strip_prefix("CTRL_L_") { format!("CTRL_R_{r}") } else if let Some(r) = n.strip_prefix("CTRL_R_") { format!("CTRL_L_{r}") } else { continue };
            assert!(ANIMAL_NAMES.contains(&m.as_str()), "{n} has no mirror");
        }
    }
}
