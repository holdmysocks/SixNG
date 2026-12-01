"""Pure-Python unit tests for scripts/blender_rigify.py (no Blender required)."""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import blender_rigify as br


def _sample_full_positions() -> dict[str, tuple[float, float, float]]:
    """Representative A-pose human skeleton positions (facing -Y, +Z up)."""
    return {
        "SKEL_ROOT": (0.0, 0.0, -0.03),
        "SKEL_Pelvis": (0.0, 0.0, -0.03),
        "SKEL_Spine_Root": (0.0, 0.0, -0.03),
        "SKEL_Spine0": (0.0, 0.0, -0.02),
        "SKEL_Spine1": (0.0, -0.01, 0.04),
        "SKEL_Spine2": (0.0, -0.005, 0.10),
        "SKEL_Spine3": (0.0, 0.01, 0.16),
        "SKEL_Spine4": (0.0, 0.03, 0.23),
        "SKEL_Spine5": (0.0, 0.04, 0.32),
        "SKEL_Spine6": (0.0, 0.03, 0.42),
        "SKEL_Neck0": (0.0, 0.03, 0.42),
        "SKEL_Neck1": (0.0, 0.01, 0.46),
        "SKEL_Neck2": (0.0, -0.005, 0.51),
        "SKEL_Head": (0.0, -0.015, 0.56),
        "SKEL_L_Thigh": (0.09, -0.004, -0.09),
        "SKEL_R_Thigh": (-0.09, -0.004, -0.09),
    }


def _all_rigify_def_bones() -> set[str]:
    bones = {"root"} | {f"DEF-spine{s}" for s in ("", ".001", ".002", ".003", ".004", ".005", ".006")}
    for side in ("L", "R"):
        bones.update({
            f"DEF-shoulder.{side}",
            f"DEF-upper_arm.{side}",
            f"DEF-upper_arm.{side}.001",
            f"DEF-forearm.{side}",
            f"DEF-forearm.{side}.001",
            f"DEF-hand.{side}",
            f"DEF-thigh.{side}",
            f"DEF-thigh.{side}.001",
            f"DEF-shin.{side}",
            f"DEF-shin.{side}.001",
            f"DEF-foot.{side}",
            f"DEF-toe.{side}",
            f"DEF-thumb.01.{side}",
            f"DEF-thumb.02.{side}",
            f"DEF-thumb.03.{side}",
        })
        for _fn, palm, fing, _d in br.FINGER_DEFS:
            bones.add(f"DEF-{palm}.{side}")
            for seg in ("01", "02", "03"):
                bones.add(f"DEF-{fing}.{seg}.{side}")
    return bones


class TestBlenderRigify(unittest.TestCase):
    def test_parse_args_full(self):
        opts = br.parse_args([
            "char.glb",
            "--hair", "a.hair.glb",
            "--hair", "b.hair.glb",
            "--save", "out.blend",
            "--rig-name", "HeroRig",
            "--keep-metarig",
            "--no-hide-native",
        ])
        self.assertEqual(opts["model"], "char.glb")
        self.assertEqual(opts["hair"], ["a.hair.glb", "b.hair.glb"])
        self.assertEqual(opts["save"], "out.blend")
        self.assertEqual(opts["rig_name"], "HeroRig")
        self.assertTrue(opts["keep_metarig"])
        self.assertTrue(opts["no_hide_native"])

    def test_parse_args_empty_for_in_place_mode(self):
        opts = br.parse_args([])
        self.assertIsNone(opts["model"])
        self.assertEqual(opts["hair"], [])
        self.assertIsNone(opts["save"])
        self.assertFalse(opts["keep_metarig"])
        self.assertFalse(opts["no_hide_native"])

    def test_parse_args_rejects_unknown_option(self):
        with self.assertRaises(SystemExit):
            br.parse_args(["--bogus"])
        with self.assertRaises(SystemExit):
            br.parse_args(["--hair"])

    def test_build_spine_plan_full_seven_spine(self):
        pos = _sample_full_positions()
        segs, drv = br.build_spine_plan(pos)
        self.assertEqual(
            set(segs.keys()),
            {"spine", "spine.001", "spine.002", "spine.003", "spine.004", "spine.005", "spine.006"},
        )
        # Verify continuous connected chain from pelvis -> head
        self.assertEqual(segs["spine"][1], segs["spine.001"][0])
        self.assertEqual(segs["spine.001"][1], segs["spine.002"][0])
        self.assertEqual(segs["spine.002"][1], segs["spine.003"][0])
        self.assertEqual(segs["spine.003"][1], segs["spine.004"][0])
        self.assertEqual(segs["spine.004"][1], segs["spine.005"][0])
        self.assertEqual(segs["spine.005"][1], segs["spine.006"][0])
        self.assertEqual(segs["spine.006"][0], pos["SKEL_Head"])
        self.assertGreater(segs["spine.006"][1][2], pos["SKEL_Head"][2] + 0.12)

        # Every spine/neck/head/pelvis bone is mapped
        self.assertEqual(drv["SKEL_Pelvis"], "DEF-spine")
        self.assertEqual(drv["SKEL_Spine_Root"], "DEF-spine")
        self.assertEqual(drv["SKEL_Spine6"], "DEF-spine.003")
        self.assertEqual(drv["SKEL_Neck0"], "DEF-spine.004")
        self.assertEqual(drv["SKEL_Neck2"], "DEF-spine.005")
        self.assertEqual(drv["SKEL_Head"], "DEF-spine.006")
        for i in range(7):
            self.assertIn(f"SKEL_Spine{i}", drv)

    def test_build_spine_plan_simplified_four_spine(self):
        pos = {
            "SKEL_Pelvis": (0.0, 0.0, 0.0),
            "SKEL_Spine0": (0.0, 0.0, 0.05),
            "SKEL_Spine1": (0.0, 0.0, 0.16),
            "SKEL_Spine2": (0.0, 0.0, 0.28),
            "SKEL_Spine3": (0.0, 0.0, 0.40),
            "SKEL_Neck0": (0.0, 0.0, 0.44),
            "SKEL_Head": (0.0, 0.0, 0.56),
        }
        segs, drv = br.build_spine_plan(pos)
        self.assertEqual(len(segs), 7)
        self.assertEqual(drv["SKEL_Spine3"], "DEF-spine.003")
        self.assertEqual(drv["SKEL_Neck0"], "DEF-spine.004")
        self.assertEqual(drv["SKEL_Head"], "DEF-spine.006")

    def test_build_spine_plan_requires_pelvis_and_head(self):
        with self.assertRaises(ValueError):
            br.build_spine_plan({"SKEL_Pelvis": (0.0, 0.0, 0.0)})
        with self.assertRaises(ValueError):
            br.build_spine_plan({"SKEL_Head": (0.0, 0.0, 0.5)})

    def test_build_constraint_map_filters_present_bones(self):
        pos = _sample_full_positions()
        _segs, spine_drv = br.build_spine_plan(pos)
        rig_defs = _all_rigify_def_bones()

        # Full skeleton set
        native_full = set(pos.keys())
        for side in ("L", "R"):
            native_full.update({
                f"SKEL_{side}_Clavicle", f"SKEL_{side}_UpperArm",
                f"SKEL_{side}_Forearm", f"SKEL_{side}_Hand",
                f"RB_{side}_Wrist01", f"RB_{side}_Wrist02",
                f"SKEL_{side}_Thigh", f"SKEL_{side}_Calf",
                f"SKEL_{side}_Foot", f"SKEL_{side}_Toe0",
                f"SKEL_{side}_Finger00", f"SKEL_{side}_Finger01", f"SKEL_{side}_Finger02",
            })
            for d in ("1", "2", "3", "4"):
                for j in ("0", "1", "2", "3"):
                    native_full.add(f"SKEL_{side}_Finger{d}{j}")

        pairs_full = br.build_constraint_map(native_full, rig_defs, spine_drv)
        self.assertEqual(len(pairs_full), 72)
        self.assertIn(("SKEL_ROOT", "root"), pairs_full)
        self.assertIn(("RB_L_Wrist01", "DEF-forearm.L.001"), pairs_full)
        self.assertIn(("SKEL_R_Finger10", "DEF-palm.01.R"), pairs_full)

        # Simplified skeleton (no RB_*, no metacarpals, no fingers)
        native_simple = {
            "SKEL_ROOT", "SKEL_Pelvis", "SKEL_Spine0", "SKEL_Head",
            "SKEL_L_UpperArm", "SKEL_L_Forearm", "SKEL_L_Hand",
            "SKEL_L_Thigh", "SKEL_L_Calf", "SKEL_L_Foot",
        }
        pairs_simple = br.build_constraint_map(native_simple, rig_defs, spine_drv)
        self.assertEqual(len(pairs_simple), len(native_simple))

    def test_ensure_subtle_bend_only_offsets_straight_limbs(self):
        # Strictly straight vertical leg -> knee pushed forward (-Y) by min_offset
        hip = (0.1, 0.0, 0.9)
        knee_straight = (0.1, 0.0, 0.5)
        ankle = (0.1, 0.0, 0.1)
        bent = br.ensure_subtle_bend(hip, knee_straight, ankle, (0.0, -1.0, 0.0), min_offset=0.01)
        self.assertLess(bent[1], -0.009)

        # Already naturally bent knee -> preserved untouched
        knee_natural = (0.1, -0.025, 0.5)
        kept = br.ensure_subtle_bend(hip, knee_natural, ankle, (0.0, -1.0, 0.0), min_offset=0.01)
        self.assertEqual(kept, knee_natural)

    def test_compute_palm_inward_normal_both_sides(self):
        # Left hand pointing down-outward with fingers curving inward (-X)
        n_l = br.compute_palm_inward_normal(
            "L",
            hand_pos=(0.516, -0.161, 0.046),
            index_knuckle=(0.548, -0.229, 0.012),
            pinky_knuckle=(0.565, -0.179, -0.016),
            index_mid=(0.557, -0.257, -0.019),
            index_tip=(0.553, -0.267, -0.040),
        )
        # Right hand mirrored across X
        n_r = br.compute_palm_inward_normal(
            "R",
            hand_pos=(-0.516, -0.161, 0.046),
            index_knuckle=(-0.548, -0.229, 0.012),
            pinky_knuckle=(-0.565, -0.179, -0.016),
            index_mid=(-0.557, -0.257, -0.019),
            index_tip=(-0.553, -0.267, -0.040),
        )
        # Left palm faces -X (medially), right palm faces +X (medially)
        self.assertLess(n_l[0], -0.5)
        self.assertGreater(n_r[0], 0.5)


if __name__ == "__main__":
    unittest.main()
