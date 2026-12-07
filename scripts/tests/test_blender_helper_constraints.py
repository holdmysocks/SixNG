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
        "SKEL_Head": "SKEL_Spine5",
        "RB_Neck_1": "SKEL_Spine5",
        # Left arm
        "SKEL_L_Clavicle": "SKEL_Spine5",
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
        # Right leg (partial, to verify R-side symmetry)
        "SKEL_R_Thigh": "SKEL_Pelvis",
        "SKEL_R_Calf": "SKEL_R_Thigh",
        # MH_* helpers (mix of proximal and distal parenting)
        "MH_L_ElbowUpper": "SKEL_L_UpperArm",
        "MH_L_ElbowLower": "SKEL_L_Forearm",
        "MH_L_OuterElbow": "BM_L_Forearm",
        "MH_L_KneeRear": "RB_L_Thigh03",
        "MH_L_Knee": "BM_L_Calf",
        "MH_L_KneeCrease": "BM_L_Calf",
        "MH_L_HumerusHead": "SKEL_L_Clavicle",
        "MH_L_ArmPit": "SKEL_Spine4",
        "MH_L_HipFront": "BM_pelvis",
        "MH_L_WristVolumeTop": "RB_L_Wrist01",
        "MH_L_Wrist": "SKEL_L_Forearm",
        "MH_L_Finger00": "SKEL_L_Hand",
        "MH_L_Finger01Bulge": "SKEL_L_Finger00",
        "MH_L_Finger10Bulge": "SKEL_L_Finger10",
        "MH_L_Finger11": "SKEL_L_Finger11",
        "MH_L_Toe": "SKEL_L_Foot",
        # GM_* helpers (including merged .3 duplicate and excluded GM_CULL_*)
        "GM_U01_L_Elbow_CF": "SKEL_L_Forearm",
        "GM_U01_L_Elbow_O": "SKEL_L_Forearm",
        "GM_U01_L_Elbow_CB.3": "SKEL_L_Forearm",
        "GM_CULL_L_Elbow_CF": "SKEL_L_Forearm",
        "GM_L01_L_Knee_CF": "RB_L_Thigh03",
        "GM_U01_L_Delt_O": "SKEL_L_Clavicle",
        "GM_U01_L_Armpit": "SKEL_Spine4",
        "GM_U01_L_Trap": "SKEL_Spine5",
        "GM_L01_C_Pelvis_LF": "SKEL_Pelvis",
        "GM_L01_C_Pelvis_RB": "SKEL_Pelvis",
        "GM_L01_C_Pelvis_CF": "SKEL_Pelvis",
        # Already driven via RB_L_Thigh01 / RB_L_Shoulder01 parenting -> must NOT be double-constrained
        "GM_L01_L_Thigh01_CF": "RB_L_Thigh01",
        "GM_U01_L_UpperArm01_O": "RB_L_Shoulder01",
    }


class TestBlenderHelperConstraints(unittest.TestCase):
    def test_parse_args(self):
        opts = bhc.parse_args([])
        self.assertIsNone(opts["model"])
        self.assertFalse(opts["clear"])
        self.assertTrue(opts["enable_roll"])
        self.assertTrue(opts["enable_bend"])
        self.assertIsNone(opts["save"])

        opts2 = bhc.parse_args(["char.glb", "--no-roll", "--save", "out.blend"])
        self.assertEqual(opts2["model"], "char.glb")
        self.assertFalse(opts2["enable_roll"])
        self.assertTrue(opts2["enable_bend"])
        self.assertEqual(opts2["save"], "out.blend")

        opts3 = bhc.parse_args(["--clear", "--no-bend"])
        self.assertTrue(opts3["clear"])
        self.assertFalse(opts3["enable_bend"])

        for bad in (["--unknown"], ["--save"], ["a.glb", "b.glb"]):
            with self.assertRaises(SystemExit):
                bhc.parse_args(bad)

    def test_strip_duplicate_suffix(self):
        self.assertEqual(bhc.strip_duplicate_suffix("GM_U01_L_Elbow_CB.3"), "GM_U01_L_Elbow_CB")
        self.assertEqual(bhc.strip_duplicate_suffix("GM_U01_L_Elbow_CB.12"), "GM_U01_L_Elbow_CB")
        self.assertEqual(bhc.strip_duplicate_suffix("GM_U01_L_Elbow_CB"), "GM_U01_L_Elbow_CB")
        self.assertEqual(bhc.strip_duplicate_suffix("SKEL_Head.alt"), "SKEL_Head.alt")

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

        # All constraints tagged with SixNG_ prefix
        for spec in specs.values():
            self.assertTrue(spec.name.startswith(bhc.CONSTRAINT_PREFIX))
            self.assertEqual(spec.kind, "roll_twist")

    def test_bend_constraints_proximal_vs_distal_and_filters(self):
        hier = _sample_ped_hierarchy()
        specs = {s.bone: s for s in bhc.plan_helper_constraints(hier, enable_roll=False, enable_bend=True)}

        # Distal-parented elbow & knee helpers -> bend_counter (invert=True)
        for distal_bone, expected_target in (
            ("GM_U01_L_Elbow_CF", "SKEL_L_Forearm"),
            ("GM_U01_L_Elbow_O", "SKEL_L_Forearm"),
            ("GM_U01_L_Elbow_CB.3", "SKEL_L_Forearm"),
            ("MH_L_ElbowLower", "SKEL_L_Forearm"),
            ("MH_L_OuterElbow", "SKEL_L_Forearm"),
            ("MH_L_Knee", "SKEL_L_Calf"),
            ("MH_L_KneeCrease", "SKEL_L_Calf"),
        ):
            self.assertIn(distal_bone, specs)
            self.assertEqual(specs[distal_bone].target, expected_target)
            self.assertEqual(specs[distal_bone].kind, "bend_counter")
            self.assertTrue(specs[distal_bone].invert)
            self.assertAlmostEqual(specs[distal_bone].influence, 0.50)

        # Proximal-parented helpers -> bend_follow (invert=False)
        for prox_bone, expected_target, expected_inf in (
            ("MH_L_ElbowUpper", "SKEL_L_Forearm", 0.50),
            ("GM_L01_L_Knee_CF", "SKEL_L_Calf", 0.50),
            ("MH_L_KneeRear", "SKEL_L_Calf", 0.50),
            ("GM_U01_L_Delt_O", "SKEL_L_UpperArm", 0.50),
            ("MH_L_HumerusHead", "SKEL_L_UpperArm", 0.50),
            ("GM_U01_L_Armpit", "SKEL_L_UpperArm", 0.35),
            ("MH_L_ArmPit", "SKEL_L_UpperArm", 0.35),
            ("GM_U01_L_Trap", "SKEL_L_Clavicle", 0.50),
            ("MH_L_HipFront", "SKEL_L_Thigh", 0.40),
            ("GM_L01_C_Pelvis_LF", "SKEL_L_Thigh", 0.25),
            ("GM_L01_C_Pelvis_RB", "SKEL_R_Thigh", 0.25),
            ("MH_L_Wrist", "SKEL_L_Hand", 0.50),
            ("MH_L_Finger00", "SKEL_L_Finger00", 0.50),
            ("MH_L_Finger01Bulge", "SKEL_L_Finger01", 0.50),
            ("MH_L_Finger10Bulge", "SKEL_L_Finger11", 0.50),
            ("MH_L_Finger11", "SKEL_L_Finger12", 0.50),
            ("MH_L_Toe", "SKEL_L_Toe0", 0.50),
        ):
            self.assertIn(prox_bone, specs)
            self.assertEqual(specs[prox_bone].target, expected_target)
            self.assertEqual(specs[prox_bone].kind, "bend_follow")
            self.assertFalse(specs[prox_bone].invert)
            self.assertAlmostEqual(specs[prox_bone].influence, expected_inf)

        # Wrist volume helper parented to RB_L_Wrist01 uses bend_swing_yz to avoid double-twist
        self.assertEqual(specs["MH_L_WristVolumeTop"].kind, "bend_swing_yz")
        self.assertEqual(specs["MH_L_WristVolumeTop"].target, "SKEL_L_Hand")

        # Excluded: GM_CULL_*, center pelvis CF, and RB-parented Thigh01/UpperArm01 (already roll-driven)
        for skipped in (
            "GM_CULL_L_Elbow_CF",
            "GM_L01_C_Pelvis_CF",
            "GM_L01_L_Thigh01_CF",
            "GM_U01_L_UpperArm01_O",
        ):
            self.assertNotIn(skipped, specs)

    def test_planner_forbids_cycles_and_missing_targets(self):
        # Pathological hierarchy where MH_L_ElbowUpper is an ancestor of SKEL_L_Forearm -> must be skipped
        cyclic_hier = {
            "SKEL_ROOT": None,
            "MH_L_ElbowUpper": "SKEL_ROOT",
            "SKEL_L_Forearm": "MH_L_ElbowUpper",
            "RB_L_Wrist01": "SKEL_L_Forearm",  # SKEL_L_Hand is missing -> must be skipped
        }
        specs = bhc.plan_helper_constraints(cyclic_hier)
        self.assertEqual(specs, [])


if __name__ == "__main__":
    unittest.main()
