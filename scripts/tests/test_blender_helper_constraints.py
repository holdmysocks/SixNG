"""Pure-Python unit tests for scripts/blender_helper_constraints.py (no Blender required)."""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import blender_helper_constraints as bhc


def _sample_ped_hierarchy() -> dict[str, str | None]:
    """Representative GTA VI RAGE ped hierarchy spanning SKEL, RB, MH, GM, and BM chains."""
    return {
        "SKEL_ROOT": None,
        "SKEL_Pelvis": "SKEL_ROOT",
        "BM_pelvis": "SKEL_Pelvis",
        "SKEL_Spine4": "SKEL_Pelvis",
        "SKEL_Spine5": "SKEL_Spine4",
        "SKEL_Neck0": "SKEL_Spine5",
        "SKEL_Head": "SKEL_Neck0",
        "RB_Neck_1": "SKEL_Spine5",
        # Left arm
        "SKEL_L_Clavicle": "SKEL_Spine5",
        "BM_L_Clavicle": "SKEL_L_Clavicle",
        "BM_L_DeltoidBack": "BM_L_Clavicle",
        "BM_L_DeltoidFront": "BM_L_Clavicle",
        "BM_L_DeltoidMid": "BM_L_Clavicle",
        "BM_L_Pectoralis": "SKEL_Spine5",
        "BM_L_PectoralisLo": "SKEL_Spine4",
        "BM_L_Scapula": "BM_L_Clavicle",
        "BM_L_Trapezius": "BM_L_Clavicle",
        "BM_L_Tricep": "SKEL_L_UpperArm",
        "SKEL_L_UpperArm": "SKEL_L_Clavicle",
        "RB_L_Shoulder01": "SKEL_L_UpperArm",
        "RB_L_Shoulder02": "SKEL_L_UpperArm",
        "RB_L_Shoulder03": "SKEL_L_UpperArm",
        "SKEL_L_Forearm": "SKEL_L_UpperArm",
        "BM_L_Forearm": "SKEL_L_Forearm",
        "RB_L_Wrist01": "SKEL_L_Forearm",
        "RB_L_Wrist02": "SKEL_L_Forearm",
        "RB_L_Wrist03": "SKEL_L_Forearm",
        "SKEL_L_Hand": "SKEL_L_Forearm",
        "SKEL_L_Finger00": "SKEL_L_Hand",
        "SKEL_L_Finger01": "SKEL_L_Finger00",
        "SKEL_L_Finger10": "SKEL_L_Hand",
        "SKEL_L_Finger11": "SKEL_L_Finger10",
        "SKEL_L_Finger12": "SKEL_L_Finger11",
        # Right arm (for L/R mirror tests)
        "SKEL_R_Clavicle": "SKEL_Spine5",
        "SKEL_R_UpperArm": "SKEL_R_Clavicle",
        "SKEL_R_Forearm": "SKEL_R_UpperArm",
        "BM_R_Pectoralis": "SKEL_Spine5",
        "BM_R_DeltoidFront": "SKEL_R_Clavicle",
        "BM_R_Trapezius": "SKEL_R_Clavicle",
        # Left leg
        "SKEL_L_Thigh": "SKEL_Pelvis",
        "RB_L_Hip": "SKEL_L_Thigh",
        "RB_L_Thigh01": "SKEL_L_Thigh",
        "RB_L_Thigh02": "SKEL_L_Thigh",
        "RB_L_ThighRoll": "SKEL_L_Thigh",
        "RB_L_Thigh03": "SKEL_L_Thigh",
        "SKEL_L_Calf": "SKEL_L_Thigh",
        "BM_L_Calf": "SKEL_L_Calf",
        "SKEL_L_Foot": "SKEL_L_Calf",
        "SKEL_L_Toe0": "SKEL_L_Foot",
        # Right leg (partial, without RB_R_Thigh03 to verify SKEL_R_Thigh fallback)
        "SKEL_R_Thigh": "SKEL_Pelvis",
        "SKEL_R_Calf": "SKEL_R_Thigh",
        # MH_* helpers
        "MH_L_ElbowUpper": "SKEL_L_UpperArm",
        "MH_L_ElbowLower": "SKEL_L_Forearm",
        "MH_L_OuterElbow": "BM_L_Forearm",
        "MH_L_KneeRear": "RB_L_Thigh03",
        "MH_L_Knee": "BM_L_Calf",
        "MH_L_KneeCrease": "BM_L_Calf",
        "MH_L_Calf": "BM_L_Calf",
        "MH_R_Knee": "SKEL_R_Calf",
        "MH_L_HumerusHead": "SKEL_L_Clavicle",
        "MH_L_ArmPit": "SKEL_Spine4",
        "MH_L_Bicep": "RB_L_Shoulder01",
        "MH_L_TricepLower": "RB_L_Shoulder03",
        "MH_L_Latissimus": "SKEL_Spine4",
        "MH_L_HipFront": "BM_pelvis",
        "MH_L_HipSide": "BM_pelvis",
        "MH_R_HipSide": "BM_pelvis",
        "MH_L_Butt": "SKEL_Pelvis",
        "MH_L_WristVolumeTop": "RB_L_Wrist01",
        "MH_L_Wrist": "SKEL_L_Forearm",
        "MH_L_Finger00": "SKEL_L_Hand",
        "MH_L_Finger01Bulge": "SKEL_L_Finger00",
        "MH_L_Finger10Bulge": "SKEL_L_Finger10",
        "MH_L_Finger11": "SKEL_L_Finger11",
        "MH_L_Toe": "SKEL_L_Foot",
        "MH_L_HiToe": "SKEL_L_Foot",
        # GM_* helpers (including merged .3 duplicate and excluded GM_CULL_*)
        "GM_U01_L_Elbow_CF": "SKEL_L_Forearm",
        "GM_U01_L_Elbow_O": "SKEL_L_Forearm",
        "GM_U01_L_Elbow_CB.3": "SKEL_L_Forearm",
        "GM_CULL_L_Elbow_CF": "SKEL_L_Forearm",
        "GM_U01_L_Forearm01_O": "SKEL_L_Forearm",
        "GM_U01_L_Forearm02_CB": "SKEL_L_Forearm",
        "GM_U01_L_Wrist_I": "SKEL_L_Forearm",
        "GM_L01_L_Calf01_CB": "SKEL_L_Calf",
        "GM_L01_L_Calf01_CF": "SKEL_L_Calf",
        "GM_L01_L_Calf02_CF": "SKEL_L_Calf",
        "GM_L01_L_Ankle_O": "SKEL_L_Calf",
        "GM_L01_L_Knee_CF": "RB_L_Thigh03",
        "GM_L01_L_Knee_CB": "RB_L_Thigh03",
        "GM_L01_L_Knee_O": "RB_L_Thigh03",
        "GM_L01_R_Knee_CB": "SKEL_R_Thigh",
        "GM_U01_L_Delt_O": "SKEL_L_Clavicle",
        "GM_U01_L_Delt_F": "SKEL_L_Clavicle",
        "GM_U01_L_Delt_B": "SKEL_L_Clavicle",
        "GM_U01_L_Armpit": "SKEL_Spine4",
        "GM_U01_L_Trap": "SKEL_Spine5",
        "GM_U01_C_Trap": "SKEL_Spine5",
        "GM_U01_C_Spine5_LF": "SKEL_Spine5",
        "GM_U01_C_Spine5_LB": "SKEL_Spine5",
        "GM_U01_C_Spine5_CF": "SKEL_Spine5",
        "GM_Hood_C_Spine5_LB": "SKEL_Spine5",
        "GM_U01_C_Spine4_LF": "SKEL_Spine4",
        "GM_U01_C_Spine4_RB": "SKEL_Spine4",
        "GM_U01_C_Spine4_CF": "SKEL_Spine4",
        "GM_L01_C_Pelvis_L": "SKEL_Pelvis",
        "GM_L01_C_Pelvis_LF": "SKEL_Pelvis",
        "GM_L01_C_Pelvis_RF": "SKEL_Pelvis",
        "GM_L01_C_Pelvis_LB": "SKEL_Pelvis",
        "GM_L01_C_Pelvis_CF": "SKEL_Pelvis",
        # Already driven via RB_L_Thigh01 / RB_L_Shoulder01 parenting -> must NOT be double-constrained
        "GM_L01_L_Thigh01_CF": "RB_L_Thigh01",
        "GM_U01_L_UpperArm01_O": "RB_L_Shoulder01",
        # Pre-existing mechanism bone must be ignored by planner
        "SixNG_PIVOT_L_Old": "SKEL_L_UpperArm",
    }


def _sample_limb_heads() -> dict[str, bhc.Vec3]:
    return {
        "SKEL_Neck0": (0.0, 0.0, 1.50),
        "SKEL_Head": (0.0, 0.0, 1.65),
        "SKEL_L_UpperArm": (0.20, 0.0, 1.40),
        "SKEL_L_Forearm": (0.50, 0.0, 1.40),
        "SKEL_L_Hand": (0.75, 0.0, 1.40),
        "SKEL_L_Thigh": (0.10, 0.0, 0.90),
        "SKEL_L_Calf": (0.10, 0.0, 0.45),
    }


class TestBlenderHelperConstraints(unittest.TestCase):
    def test_parse_args(self):
        opts = bhc.parse_args([])
        self.assertIsNone(opts["model"])
        self.assertFalse(opts["clear"])
        self.assertTrue(opts["enable_roll"])
        self.assertTrue(opts["enable_bend"])
        self.assertTrue(opts["enable_gm_orbits"])
        self.assertTrue(opts["enable_correctives"])
        self.assertIsNone(opts["save"])

        opts2 = bhc.parse_args(["char.glb", "--no-roll", "--no-correctives", "--gm-orbits", "--save", "out.blend"])
        self.assertEqual(opts2["model"], "char.glb")
        self.assertFalse(opts2["enable_roll"])
        self.assertTrue(opts2["enable_bend"])
        self.assertTrue(opts2["enable_gm_orbits"])
        self.assertFalse(opts2["enable_correctives"])
        self.assertEqual(opts2["save"], "out.blend")

        opts3 = bhc.parse_args(["--clear", "--no-bend", "--correctives", "--gm-orbits", "--no-gm-orbits"])
        self.assertTrue(opts3["clear"])
        self.assertFalse(opts3["enable_bend"])
        self.assertFalse(opts3["enable_gm_orbits"])
        self.assertTrue(opts3["enable_correctives"])

        for bad in (["--unknown"], ["--save"], ["a.glb", "b.glb"]):
            with self.assertRaises(SystemExit):
                bhc.parse_args(bad)

    def test_strip_duplicate_suffix_and_mech_names(self):
        self.assertEqual(bhc.strip_duplicate_suffix("GM_U01_L_Elbow_CB.3"), "GM_U01_L_Elbow_CB")
        self.assertEqual(bhc.strip_duplicate_suffix("GM_U01_L_Elbow_CB.12"), "GM_U01_L_Elbow_CB")
        self.assertEqual(bhc.strip_duplicate_suffix("GM_U01_L_Elbow_CB"), "GM_U01_L_Elbow_CB")
        self.assertEqual(bhc.strip_duplicate_suffix("SKEL_Head.alt"), "SKEL_Head.alt")

        short = bhc.make_mechanism_target_name("GM_U01_L_Elbow_CB")
        self.assertEqual(short, "SixNG_TGT_GM_U01_L_Elbow_CB")
        self.assertLessEqual(len(short.encode("utf-8")), 63)

        very_long = bhc.make_mechanism_target_name("GM_" + "VeryLongGarmentBoneName" * 4)
        self.assertTrue(very_long.startswith("SixNG_TGT_"))
        self.assertLessEqual(len(very_long.encode("utf-8")), 63)

    def test_detect_twist_axis_across_orientations(self):
        # Raw glTF / RAGE (+X along limb)
        axes_x = ((1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0))
        self.assertEqual(bhc.detect_twist_axis(axes_x, (1.0, 0.0, 0.0)), ("X", 1))
        self.assertEqual(bhc.twist_euler_order("X"), "XZY")

        # Re-oriented Blender TEMPERANCE/FORTUNE (+Y along limb)
        axes_y = ((0.0, 0.0, 1.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0))
        self.assertEqual(bhc.detect_twist_axis(axes_y, (1.0, 0.0, 0.0)), ("Y", 1))
        self.assertEqual(bhc.twist_euler_order("Y"), "YXZ")

        # Flipped bone (-Y along limb)
        axes_neg_y = ((0.0, 0.0, 1.0), (-1.0, 0.0, 0.0), (0.0, -1.0, 0.0))
        self.assertEqual(bhc.detect_twist_axis(axes_neg_y, (1.0, 0.0, 0.0)), ("Y", -1))

        # +Z along limb
        axes_z = ((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), (1.0, 0.0, 0.0))
        self.assertEqual(bhc.detect_twist_axis(axes_z, (1.0, 0.0, 0.0)), ("Z", 1))
        self.assertEqual(bhc.twist_euler_order("Z"), "ZYX")

    def test_roll_and_wrist_swing_adapt_to_reoriented_and_mixed_rigs(self):
        hier = _sample_ped_hierarchy()
        heads = _sample_limb_heads()

        # Re-oriented rig (+Y along +X arm and -Z leg)
        arm_y_axes = ((0.0, 0.0, 1.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0))
        leg_y_axes = ((1.0, 0.0, 0.0), (0.0, 0.0, -1.0), (0.0, 1.0, 0.0))
        bone_axes = {
            "SKEL_L_Hand": arm_y_axes,
            "RB_L_Wrist01": arm_y_axes,
            "RB_L_Wrist02": arm_y_axes,
            "RB_L_Wrist03": arm_y_axes,
            "MH_L_WristVolumeTop": arm_y_axes,
            "SKEL_L_UpperArm": arm_y_axes,
            "RB_L_Shoulder01": arm_y_axes,
            "SKEL_L_Thigh": leg_y_axes,
            "RB_L_Thigh01": leg_y_axes,
        }
        plan = bhc.plan_helper_rig(hier, bone_heads=heads, bone_axes=bone_axes)
        by_bone = {c.bone: c for c in plan.constraints}

        for rb in ("RB_L_Wrist01", "RB_L_Wrist02", "RB_L_Wrist03", "RB_L_Shoulder01", "RB_L_Thigh01"):
            self.assertEqual(by_bone[rb].axis, "Y")
            self.assertEqual(by_bone[rb].driver_axis, "Y")
            self.assertFalse(by_bone[rb].use_owner_orient)
        self.assertEqual(by_bone["MH_L_WristVolumeTop"].kind, "bend_swing")
        self.assertEqual(by_bone["MH_L_WristVolumeTop"].axis, "Y")

        # Mixed-orientation rig: SKEL_L_Hand re-oriented to +Y while RB_L_Wrist01 stayed +X
        mixed_axes = dict(bone_axes)
        mixed_axes["RB_L_Wrist01"] = ((1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0))
        plan_mixed = bhc.plan_helper_rig(hier, bone_heads=heads, bone_axes=mixed_axes)
        c_mixed = {c.bone: c for c in plan_mixed.constraints}["RB_L_Wrist01"]
        self.assertEqual(c_mixed.axis, "X")
        self.assertEqual(c_mixed.driver_axis, "Y")
        self.assertTrue(c_mixed.use_owner_orient)
        self.assertFalse(c_mixed.invert)

        # Mixed + flipped: SKEL_L_Hand +Y vs RB_L_Wrist01 -X -> flips sign
        mixed_flip = dict(bone_axes)
        mixed_flip["RB_L_Wrist01"] = ((-1.0, 0.0, 0.0), (0.0, -1.0, 0.0), (0.0, 0.0, 1.0))
        plan_mflip = bhc.plan_helper_rig(hier, bone_heads=heads, bone_axes=mixed_flip)
        c_mflip = {c.bone: c for c in plan_mflip.constraints}["RB_L_Wrist01"]
        self.assertEqual(c_mflip.axis, "X")
        self.assertEqual(c_mflip.driver_axis, "Y")
        self.assertTrue(c_mflip.use_owner_orient)
        self.assertTrue(c_mflip.invert)

        # Flipped RB_L_Wrist02 (-Y vs Hand +Y) flips invert sign
        flipped_axes = dict(bone_axes)
        flipped_axes["RB_L_Wrist02"] = ((0.0, 0.0, 1.0), (-1.0, 0.0, 0.0), (0.0, -1.0, 0.0))
        plan_flip = bhc.plan_helper_rig(hier, bone_heads=heads, bone_axes=flipped_axes)
        c_flip = {c.bone: c for c in plan_flip.constraints}["RB_L_Wrist02"]
        self.assertEqual(c_flip.axis, "Y")
        self.assertTrue(c_flip.invert)

    def test_roll_constraints_exact_weights_and_directions(self):
        hier = _sample_ped_hierarchy()
        specs = {s.bone: s for s in bhc.plan_helper_constraints(hier, enable_roll=True, enable_bend=False)}

        # Wrist roll: Wrist01 is distal (0.75), Wrist02 mid (0.50), Wrist03 proximal (0.25), positive follow
        self.assertEqual(specs["RB_L_Wrist01"].target, "SKEL_L_Hand")
        self.assertAlmostEqual(specs["RB_L_Wrist01"].influence, 0.75)
        self.assertFalse(specs["RB_L_Wrist01"].invert)
        self.assertAlmostEqual(specs["RB_L_Wrist02"].influence, 0.50)
        self.assertAlmostEqual(specs["RB_L_Wrist03"].influence, 0.25)

        # Shoulder roll: counter-twist SKEL_L_UpperArm (01=0.75, 02=0.50, 03=0.25, invert=True)
        self.assertEqual(specs["RB_L_Shoulder01"].target, "SKEL_L_UpperArm")
        self.assertAlmostEqual(specs["RB_L_Shoulder01"].influence, 0.75)
        self.assertTrue(specs["RB_L_Shoulder01"].invert)
        self.assertAlmostEqual(specs["RB_L_Shoulder02"].influence, 0.50)
        self.assertAlmostEqual(specs["RB_L_Shoulder03"].influence, 0.25)

        # Thigh/hip roll: counter-twist SKEL_L_Thigh
        self.assertEqual(specs["RB_L_Hip"].target, "SKEL_L_Thigh")
        self.assertAlmostEqual(specs["RB_L_Hip"].influence, 0.75)
        self.assertTrue(specs["RB_L_Hip"].invert)
        self.assertAlmostEqual(specs["RB_L_Thigh01"].influence, 0.75)
        self.assertAlmostEqual(specs["RB_L_Thigh02"].influence, 0.50)
        self.assertAlmostEqual(specs["RB_L_ThighRoll"].influence, 0.35)
        self.assertAlmostEqual(specs["RB_L_Thigh03"].influence, 0.25)

        # Neck roll
        self.assertEqual(specs["RB_Neck_1"].target, "SKEL_Head")
        self.assertAlmostEqual(specs["RB_Neck_1"].influence, 0.50)
        self.assertFalse(specs["RB_Neck_1"].invert)

        for spec in specs.values():
            self.assertTrue(spec.name.startswith(bhc.CONSTRAINT_PREFIX))
            self.assertEqual(spec.kind, "roll_twist")

    def test_orbit_pivots_and_direct_bend_filters(self):
        hier = _sample_ped_hierarchy()
        # Explicit opt-out (enable_gm_orbits=False): GM_* garment helpers stay rigidly parented
        plan_no_gm = bhc.plan_helper_rig(
            hier, enable_roll=False, enable_bend=True, enable_gm_orbits=False, enable_correctives=False
        )
        self.assertEqual(plan_no_gm.correctives, ())
        orbits_no_gm = {o.bone: o for o in plan_no_gm.orbits}
        for gm_bone in (
            "GM_U01_L_Elbow_CF",
            "GM_U01_L_Elbow_O",
            "GM_U01_L_Elbow_CB.3",
            "GM_U01_L_Forearm01_O",
            "GM_U01_L_Forearm02_CB",
            "GM_L01_L_Calf01_CB",
            "GM_L01_L_Calf02_CF",
            "GM_L01_L_Knee_CF",
            "GM_L01_L_Knee_CB",
            "GM_L01_L_Knee_O",
            "GM_U01_L_Delt_O",
            "GM_U01_L_Armpit",
            "GM_U01_L_Trap",
            "GM_U01_C_Spine5_LF",
            "GM_Hood_C_Spine5_LB",
            "GM_U01_C_Spine4_LF",
            "GM_L01_C_Pelvis_LF",
            "GM_L01_C_Pelvis_L",
        ):
            self.assertNotIn(gm_bone, orbits_no_gm)
        # MH_* body orbits still active when GM orbits disabled
        for mh_bone in ("MH_L_ElbowUpper", "MH_L_KneeRear", "MH_L_HumerusHead"):
            self.assertIn(mh_bone, orbits_no_gm)

        # No unused pivots created when a joint only has GM_* helpers and enable_gm_orbits=False
        gm_only_hier = {
            "SKEL_ROOT": None,
            "SKEL_L_UpperArm": "SKEL_ROOT",
            "SKEL_L_Forearm": "SKEL_L_UpperArm",
            "GM_U01_L_Elbow_CF": "SKEL_L_Forearm",
        }
        plan_gm_off = bhc.plan_helper_rig(gm_only_hier, enable_roll=False, enable_bend=True, enable_gm_orbits=False)
        self.assertEqual(plan_gm_off.pivots, ())
        self.assertEqual(plan_gm_off.orbits, ())
        plan_gm_on = bhc.plan_helper_rig(gm_only_hier, enable_roll=False, enable_bend=True)
        self.assertEqual(len(plan_gm_on.pivots), 1)
        self.assertEqual(len(plan_gm_on.orbits), 1)

        # Default (enable_gm_orbits=True) with correctives disabled: both MH_* and GM_* helpers constrained
        plan = bhc.plan_helper_rig(
            hier, enable_roll=False, enable_bend=True, enable_correctives=False
        )
        self.assertEqual(plan.correctives, ())

        pivots = {p.name: p for p in plan.pivots}
        orbits = {o.bone: o for o in plan.orbits}
        direct = {c.bone: c for c in plan.constraints}

        # Exact joint-center pivots created with preferred RB_* parent or SKEL_* fallback
        self.assertEqual(pivots["SixNG_PIVOT_L_Elbow"].parent, "RB_L_Shoulder03")
        self.assertEqual(pivots["SixNG_PIVOT_L_Elbow"].driver, "SKEL_L_Forearm")
        self.assertEqual(pivots["SixNG_PIVOT_L_Knee"].parent, "RB_L_Thigh03")
        self.assertEqual(pivots["SixNG_PIVOT_L_Knee"].driver, "SKEL_L_Calf")
        self.assertEqual(pivots["SixNG_PIVOT_L_KneeFront"].parent, "RB_L_Thigh03")
        self.assertAlmostEqual(pivots["SixNG_PIVOT_L_KneeFront"].influence, 0.40)
        self.assertEqual(pivots["SixNG_PIVOT_L_KneeBack"].parent, "RB_L_Thigh03")
        self.assertEqual(pivots["SixNG_PIVOT_R_Knee"].parent, "SKEL_R_Thigh")  # fallback when RB_R_Thigh03 absent
        self.assertEqual(pivots["SixNG_PIVOT_L_Shoulder"].parent, "SKEL_L_Clavicle")
        self.assertEqual(pivots["SixNG_PIVOT_L_Shoulder"].driver, "SKEL_L_UpperArm")
        self.assertEqual(pivots["SixNG_PIVOT_L_Clavicle"].parent, "SKEL_Spine5")
        self.assertEqual(pivots["SixNG_PIVOT_L_Clavicle"].driver, "SKEL_L_Clavicle")
        self.assertEqual(pivots["SixNG_PIVOT_L_ClavicleLower"].parent, "SKEL_Spine4")
        self.assertEqual(pivots["SixNG_PIVOT_L_Hip"].parent, "SKEL_Pelvis")
        self.assertEqual(pivots["SixNG_PIVOT_L_Hip"].driver, "SKEL_L_Thigh")
        self.assertEqual(pivots["SixNG_PIVOT_L_HipFront"].parent, "SKEL_Pelvis")
        self.assertEqual(pivots["SixNG_PIVOT_L_HipFront"].driver, "SKEL_L_Thigh")
        self.assertEqual(pivots["SixNG_PIVOT_L_Ankle"].parent, "SKEL_L_Calf")
        self.assertEqual(pivots["SixNG_PIVOT_L_Ankle"].driver, "SKEL_L_Foot")

        # Surface-offset elbow, knee, shoulder, clavicle, hip, and ankle helpers route to orbit pivots
        for bone, exp_pivot in (
            ("GM_U01_L_Elbow_CF", "SixNG_PIVOT_L_Elbow"),
            ("GM_U01_L_Elbow_O", "SixNG_PIVOT_L_Elbow"),
            ("GM_U01_L_Elbow_CB.3", "SixNG_PIVOT_L_Elbow"),
            ("MH_L_ElbowUpper", "SixNG_PIVOT_L_Elbow"),
            ("MH_L_ElbowLower", "SixNG_PIVOT_L_Elbow"),
            ("MH_L_OuterElbow", "SixNG_PIVOT_L_Elbow"),
            ("GM_L01_L_Knee_CF", "SixNG_PIVOT_L_KneeFront"),
            ("GM_L01_L_Knee_CB", "SixNG_PIVOT_L_KneeBack"),
            ("GM_L01_L_Knee_O", "SixNG_PIVOT_L_Knee"),
            ("MH_L_KneeRear", "SixNG_PIVOT_L_Knee"),
            ("MH_L_Knee", "SixNG_PIVOT_L_Knee"),
            ("MH_L_KneeCrease", "SixNG_PIVOT_L_Knee"),
            ("MH_R_Knee", "SixNG_PIVOT_R_Knee"),
            ("GM_U01_L_Delt_O", "SixNG_PIVOT_L_Shoulder"),
            ("GM_U01_L_Delt_F", "SixNG_PIVOT_L_Shoulder"),
            ("GM_U01_L_Delt_B", "SixNG_PIVOT_L_Shoulder"),
            ("GM_U01_L_Trap", "SixNG_PIVOT_L_Clavicle"),
            ("GM_U01_C_Spine5_LF", "SixNG_PIVOT_L_Clavicle"),
            ("GM_U01_C_Spine5_LB", "SixNG_PIVOT_L_Clavicle"),
            ("GM_Hood_C_Spine5_LB", "SixNG_PIVOT_L_Clavicle"),
            ("GM_U01_C_Spine4_LF", "SixNG_PIVOT_L_ClavicleLower"),
            ("GM_U01_C_Spine4_RB", "SixNG_PIVOT_R_ClavicleLower"),
            ("GM_L01_C_Pelvis_L", "SixNG_PIVOT_L_Hip"),
            ("GM_L01_C_Pelvis_LF", "SixNG_PIVOT_L_HipFront"),
            ("GM_L01_C_Pelvis_RF", "SixNG_PIVOT_R_HipFront"),
            ("MH_L_HumerusHead", "SixNG_PIVOT_L_Shoulder"),
            ("GM_L01_L_Calf02_CF", "SixNG_PIVOT_L_Ankle"),
            ("GM_L01_L_Ankle_O", "SixNG_PIVOT_L_Ankle"),
        ):
            self.assertIn(bone, orbits)
            self.assertNotIn(bone, direct)
            self.assertEqual(orbits[bone].pivot_name, exp_pivot)
            self.assertTrue(orbits[bone].target_name.startswith("SixNG_TGT_"))

        # Helper-following GM_* garment bones track their underlying constrained RB_*/MH_* body helpers
        # (with correctives disabled, Delt/Trap/Knee_CF cleanly fall back to their dedicated pivots above)
        for bone, exp_helper, exp_scale in (
            ("GM_U01_L_Forearm01_O", "RB_L_Wrist03", "FULL"),
            ("GM_U01_L_Forearm02_CB", "MH_L_WristVolumeTop", "FULL"),
            ("GM_U01_L_Wrist_I", "MH_L_WristVolumeTop", "FULL"),
            ("GM_L01_L_Calf01_CB", "MH_L_Calf", "FULL"),
            ("GM_U01_L_Armpit", "MH_L_ArmPit", "FULL"),
            ("GM_L01_C_Pelvis_LB", "MH_L_Butt", "FULL"),
        ):
            self.assertIn(bone, orbits, f"missing default GM helper follow for {bone}")
            self.assertEqual(orbits[bone].pivot_name, exp_helper)
            self.assertEqual(orbits[bone].inherit_scale, exp_scale)
            self.assertTrue(orbits[bone].constraint_name.startswith("SixNG_GM_"))

        # Fallback: when MH_*_WristVolume* and RB_*_Wrist01 are absent, GM_*_Forearm02 uses SixNG_PIVOT_*_Wrist
        wrist_fb_hier = {
            "SKEL_ROOT": None,
            "SKEL_L_Forearm": "SKEL_ROOT",
            "SKEL_L_Hand": "SKEL_L_Forearm",
            "GM_U01_L_Forearm02_CB": "SKEL_L_Forearm",
        }
        plan_wfb = bhc.plan_helper_rig(wrist_fb_hier, enable_roll=False, enable_bend=True, enable_correctives=False)
        self.assertEqual({p.name for p in plan_wfb.pivots}, {"SixNG_PIVOT_L_Wrist"})
        self.assertEqual(plan_wfb.orbits[0].pivot_name, "SixNG_PIVOT_L_Wrist")

        # Joint-centered direct helpers: Toe at 1.0, Butt at 0.40, Wrist/Fingers at 0.50
        self.assertAlmostEqual(direct["MH_L_Toe"].influence, 1.00)
        self.assertEqual(direct["MH_L_Toe"].target, "SKEL_L_Toe0")
        self.assertAlmostEqual(direct["MH_L_Butt"].influence, 0.40)
        self.assertEqual(direct["MH_L_WristVolumeTop"].kind, "bend_swing")
        self.assertEqual(direct["MH_L_Wrist"].kind, "bend_follow")
        for fbone, ftarget in (
            ("MH_L_Finger00", "SKEL_L_Finger00"),
            ("MH_L_Finger01Bulge", "SKEL_L_Finger01"),
            ("MH_L_Finger10Bulge", "SKEL_L_Finger11"),
            ("MH_L_Finger11", "SKEL_L_Finger12"),
        ):
            self.assertEqual(direct[fbone].target, ftarget)
            self.assertAlmostEqual(direct[fbone].influence, 0.50)

        # Center/anterior non-bulge bones, GM_CULL_*, and RB-parented Thigh01/UpperArm01 are NOT double-constrained
        for skipped in (
            "GM_CULL_L_Elbow_CF",
            "GM_L01_L_Calf01_CF",
            "GM_L01_C_Pelvis_CF",
            "GM_U01_C_Spine5_CF",
            "GM_U01_C_Spine4_CF",
            "GM_U01_C_Trap",
            "MH_L_ArmPit",
            "MH_L_HipFront",
            "MH_L_HiToe",
            "GM_L01_L_Thigh01_CF",
            "GM_U01_L_UpperArm01_O",
            "SixNG_PIVOT_L_Old",
        ):
            self.assertNotIn(skipped, orbits)
            self.assertNotIn(skipped, direct)

    def test_corrective_muscles_mirror_symmetry_axis_remap_and_no_orphans(self):
        import math

        hier = _sample_ped_hierarchy()
        plan = bhc.plan_helper_rig(hier, enable_roll=False, enable_bend=True, enable_correctives=True)
        orbits = {o.bone: o for o in plan.orbits}
        corrs = plan.correctives
        self.assertGreater(len(corrs), 25)

        # Every corrective constraint starts with SixNG_Corr_, has from_min <= from_max, and safe scale >= 0.35
        for c in corrs:
            self.assertTrue(c.name.startswith(bhc.CORR_PREFIX))
            self.assertLessEqual(c.from_min_rad, c.from_max_rad)
            if c.map_to == "SCALE":
                for _ax, lo, hi in c.outputs:
                    self.assertGreaterEqual(min(lo, hi), 0.35)

        # MH_*_Knee and MH_*_KneeCrease are superseded by SixNG_Corr_* -> zero orphaned orbit targets!
        for superseded in ("MH_L_Knee", "MH_L_KneeCrease", "MH_R_Knee"):
            self.assertNotIn(superseded, orbits)
        # MH_L_KneeRear and GM_L01_L_Knee_O remain on SixNG_PIVOT_L_Knee;
        # GM_L01_L_Knee_CF tracks the active MH_L_Knee patella corrective;
        # GM_L01_L_Knee_CB routes to crease-compressed SixNG_PIVOT_L_KneeBack.
        self.assertEqual(orbits["MH_L_KneeRear"].pivot_name, "SixNG_PIVOT_L_Knee")
        self.assertEqual(orbits["GM_L01_L_Knee_O"].pivot_name, "SixNG_PIVOT_L_Knee")
        self.assertEqual(orbits["GM_L01_L_Knee_CF"].pivot_name, "MH_L_Knee")
        self.assertEqual(orbits["GM_L01_L_Knee_CB"].pivot_name, "SixNG_PIVOT_L_KneeBack")
        # Active BM_*_Deltoid* and BM_*_Trapezius correctives are tracked by GM_*_Delt_* / GM_*_Trap
        self.assertEqual(orbits["GM_U01_L_Delt_O"].pivot_name, "BM_L_DeltoidMid")
        self.assertEqual(orbits["GM_U01_L_Delt_F"].pivot_name, "BM_L_DeltoidFront")
        self.assertEqual(orbits["GM_U01_L_Delt_B"].pivot_name, "BM_L_DeltoidBack")
        self.assertEqual(orbits["GM_U01_L_Trap"].pivot_name, "BM_L_Trapezius")
        self.assertEqual(orbits["GM_U01_L_Trap"].inherit_scale, "NONE")
        # Pelvis front/side stay on true hip-joint pivots (never waist-height MH_*_HipFront/HipSide)
        self.assertEqual(orbits["GM_L01_C_Pelvis_LF"].pivot_name, "SixNG_PIVOT_L_HipFront")
        self.assertEqual(orbits["GM_L01_C_Pelvis_L"].pivot_name, "SixNG_PIVOT_L_Hip")
        # Mechanism correctives exist and mirror cleanly across L/R for KneeBack & HipFront
        kc_l = [c for c in corrs if c.bone == "SixNG_PIVOT_L_KneeBack"]
        kc_r = [c for c in corrs if c.bone == "SixNG_PIVOT_R_KneeBack"]
        self.assertEqual(len(kc_l), 1)
        self.assertEqual(len(kc_r), 1)
        self.assertEqual(kc_l[0].map_to, "SCALE")
        self.assertAlmostEqual(kc_l[0].from_min_rad, kc_r[0].from_min_rad, places=4)
        hf_l = [c for c in corrs if c.bone == "SixNG_PIVOT_L_HipFront"]
        hf_r = [c for c in corrs if c.bone == "SixNG_PIVOT_R_HipFront"]
        self.assertEqual(len(hf_l), 1)
        self.assertEqual(len(hf_r), 1)
        self.assertEqual(hf_l[0].map_to, "LOCATION")
        self.assertAlmostEqual(hf_l[0].from_max_rad, hf_r[0].from_max_rad, places=4)
        # Right knee pivot is NOT created when no active orbits remain on it
        self.assertNotIn("SixNG_PIVOT_R_Knee", {p.name for p in plan.pivots})
        # Disabling GM orbits leaves zero orphaned GM-only pivots or mechanism correctives
        plan_no_gm = bhc.plan_helper_rig(
            hier, enable_roll=False, enable_bend=True, enable_gm_orbits=False, enable_correctives=True
        )
        for p in plan_no_gm.pivots:
            self.assertNotIn("Hip", p.name)
            self.assertNotIn("Clavicle", p.name)
            self.assertNotIn("KneeBack", p.name)
            self.assertNotIn("KneeFront", p.name)
        for c in plan_no_gm.correctives:
            self.assertFalse(c.bone.startswith("SixNG_PIVOT_"))

        # Verify exact L/R mirror symmetry on canonical fallback:
        # MH_L_HipSide abduction is Z in [-180, 0] -> MH_R_HipSide MUST mirror to Z in [0, +180]!
        hip_l = [c for c in corrs if c.bone == "MH_L_HipSide" and c.map_to == "ROTATION"][0]
        hip_r = [c for c in corrs if c.bone == "MH_R_HipSide" and c.map_to == "ROTATION"][0]
        self.assertAlmostEqual(math.degrees(hip_l.from_min_rad), -180.0, places=3)
        self.assertAlmostEqual(math.degrees(hip_l.from_max_rad), 0.0, places=3)
        self.assertAlmostEqual(math.degrees(hip_r.from_min_rad), 0.0, places=3)
        self.assertAlmostEqual(math.degrees(hip_r.from_max_rad), 180.0, places=3)
        self.assertAlmostEqual(math.degrees(hip_l.outputs[0][1]), 90.0, places=3)
        self.assertAlmostEqual(math.degrees(hip_l.outputs[0][2]), 0.0, places=3)
        self.assertAlmostEqual(math.degrees(hip_r.outputs[0][1]), 0.0, places=3)
        self.assertAlmostEqual(math.degrees(hip_r.outputs[0][2]), 90.0, places=3)

        # BM_L_DeltoidFront location flips Y sign on Right side
        df_l = [c for c in corrs if c.bone == "BM_L_DeltoidFront" and c.map_to == "LOCATION"][0]
        df_r = [c for c in corrs if c.bone == "BM_R_DeltoidFront" and c.map_to == "LOCATION"][0]
        self.assertAlmostEqual(df_l.outputs[0][1], -0.20, places=4)
        self.assertAlmostEqual(df_r.outputs[0][1], +0.20, places=4)

        # Verify dynamic axis remapping under TEMPERANCE (+Y along limb, +X back, +Z flex)
        heads = _sample_limb_heads()
        heads["SKEL_L_Clavicle"] = (0.05, 0.0, 1.40)
        # TEMPERANCE clavicle: X_t = +Y_world (back), Y_t = +X_world (along), Z_t = +Z_world (flex)
        clav_temp = ((0.0, 1.0, 0.0), (1.0, 0.0, 0.0), (0.0, 0.0, 1.0))
        # TEMPERANCE pectoralis: Y_bl (-back) maps to -Y_t (flipped!)
        pec_temp = ((1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0))
        plan_t = bhc.plan_helper_rig(
            hier,
            bone_heads=heads,
            bone_axes={"SKEL_L_Clavicle": clav_temp, "BM_L_Pectoralis": pec_temp},
            enable_roll=False,
            enable_bend=False,
            enable_correctives=True,
        )
        pec_c = [c for c in plan_t.correctives if c.bone == "BM_L_Pectoralis"][0]
        self.assertEqual(pec_c.from_axis, "X")  # Z_bl -> +X under TEMPERANCE
        self.assertEqual(pec_c.outputs[0][0], "Y")
        self.assertAlmostEqual(math.degrees(pec_c.outputs[0][1]), -90.0, places=3)  # flipped because Y_t = +back = -Y_bl

    def test_planner_forbids_cycles_and_missing_targets(self):
        cyclic_hier = {
            "SKEL_ROOT": None,
            "SKEL_L_UpperArm": "SKEL_ROOT",
            "MH_L_ElbowUpper": "SKEL_L_UpperArm",
            "SKEL_L_Forearm": "MH_L_ElbowUpper",  # pathological: helper is ancestor of Forearm -> must skip
            "RB_L_Wrist01": "SKEL_L_Forearm",  # SKEL_L_Hand missing -> must skip
        }
        plan = bhc.plan_helper_rig(cyclic_hier)
        self.assertEqual(plan.constraints, ())
        self.assertEqual(plan.pivots, ())
        self.assertEqual(plan.orbits, ())
        self.assertEqual(plan.correctives, ())


if __name__ == "__main__":
    unittest.main()
