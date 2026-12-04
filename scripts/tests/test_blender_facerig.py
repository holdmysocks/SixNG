"""Pure-Python unit tests for scripts/blender_facerig.py (no Blender required)."""

import math
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import blender_facerig as bf


class TestBlenderFaceRig(unittest.TestCase):
    def test_driver_tables_complete_and_clean(self):
        self.assertEqual(len(bf.DIRECT_DRIVERS), 99)
        self.assertEqual(len(bf.CORRECTIVE_DRIVERS), 241)
        # Every control bone referenced in DIRECT_DRIVERS must appear in BOARD_LAYOUT.
        bones = {b for _r, _k, b, _t, _s in bf.DIRECT_DRIVERS}
        self.assertEqual(bones, set(bf.BOARD_LAYOUT.keys()))
        self.assertEqual(len(bf.BOARD_LAYOUT), 41)

    def test_board_layout_has_no_overlapping_controls(self):
        items = list(bf.BOARD_LAYOUT.items())
        for i, (n1, (x1, z1)) in enumerate(items):
            for n2, (x2, z2) in items[i + 1 :]:
                dist = math.hypot(x1 - x2, z1 - z2)
                self.assertGreaterEqual(
                    dist,
                    0.025,
                    f"Controls {n1} and {n2} are too close ({dist:.4f} m)",
                )

    def test_control_limits_and_roll_symmetry(self):
        limits = bf.control_bone_limits()
        self.assertEqual(set(limits.keys()), set(bf.BOARD_LAYOUT.keys()))
        # Jaw has 3-axis +-0.01 m travel
        self.assertEqual(limits["Jaw"]["LOC_X"], (-0.01, 0.01))
        self.assertEqual(limits["Jaw"]["LOC_Y"], (-0.01, 0.01))
        self.assertEqual(limits["Jaw"]["LOC_Z"], (-0.01, 0.01))
        # UpperLip.L/R have LOC_Y (+-0.01) and ROT_Z (+-1/3 rad)
        self.assertAlmostEqual(limits["UpperLip.L"]["ROT_Z"][1], 1.0 / 3.0)
        self.assertAlmostEqual(limits["UpperLip.R"]["ROT_Z"][0], -1.0 / 3.0)
        # Rolls mirror left/centre vs right
        self.assertAlmostEqual(bf.control_bone_roll("Brow.L"), -math.pi * 0.5)
        self.assertAlmostEqual(bf.control_bone_roll("Jaw"), -math.pi * 0.5)
        self.assertAlmostEqual(bf.control_bone_roll("Brow.R"), math.pi * 0.5)

    def test_classify_mesh_candidates_generic(self):
        head_keys = {f"face_{i:03d}_test" for i in range(400)} | {"Basis"}
        teeth_keys = {"Basis", "face_036_jaw_open_mid", "face_039_jaw_open"}
        eye_keys = {"Basis"}
        head, teeth = bf.classify_mesh_candidates([
            ("char_eyes/geom00_0", eye_keys),
            ("char_teeth/geom00_0", teeth_keys),
            ("char_head_custom/geom00_0", head_keys),
        ])
        self.assertEqual(head, "char_head_custom/geom00_0")
        self.assertEqual(teeth, "char_teeth/geom00_0")

        # Works cleanly when no teeth mesh exists.
        head2, teeth2 = bf.classify_mesh_candidates([("only_head", head_keys)])
        self.assertEqual(head2, "only_head")
        self.assertIsNone(teeth2)

    def test_filter_drivers_skips_missing_keys_and_dependencies(self):
        head_keys = {
            "face_000_l_innerbrow_raise",
            "face_004_l_outerbrow_raiser",
            "face_149_l_innerbrow_raise_x_outerbrow_raiser",
            # Present corrective whose dependency `face_006_l_brow_in` is missing:
            "face_153_l_innerbrow_raise_x_outerbrow_raiser_x_brow_in",
            "face_039_jaw_open",
        }
        teeth_keys = {"face_039_jaw_open"}
        kept_d, kept_c, skipped = bf.filter_drivers(head_keys, teeth_keys)
        self.assertEqual({r[1] for r in kept_d if r[0] == "HEAD"}, {"face_000_l_innerbrow_raise", "face_004_l_outerbrow_raiser", "face_039_jaw_open"})
        self.assertEqual({r[1] for r in kept_d if r[0] == "TEETH"}, {"face_039_jaw_open"})
        self.assertEqual({r[1] for r in kept_c}, {"face_149_l_innerbrow_raise_x_outerbrow_raiser"})
        self.assertTrue(any("face_153_l_innerbrow_raise_x_outerbrow_raiser_x_brow_in" in s for s in skipped))

    def test_corrective_expression_single_and_or_pair(self):
        expr, vars_ = bf.build_corrective_spec(("face_000_a", ("face_039_jaw_open", "face_035_jaw_close")))
        self.assertEqual(expr, "1*min(1,max(0,v0_0))*min(1,max(0,max(v1_0,v1_1)))")
        self.assertEqual(
            vars_,
            [("v0_0", "face_000_a"), ("v1_0", "face_039_jaw_open"), ("v1_1", "face_035_jaw_close")],
        )

    def test_parse_args(self):
        opts = bf.parse_args(["char.glb", "--save", "out.blend", "--rig-name", "MyFace", "--board-side", "right", "--no-eyes"])
        self.assertEqual(opts["model"], "char.glb")
        self.assertEqual(opts["save"], "out.blend")
        self.assertEqual(opts["rig_name"], "MyFace")
        self.assertEqual(opts["board_side"], "right")
        self.assertTrue(opts["no_eyes"])


if __name__ == "__main__":
    unittest.main()
