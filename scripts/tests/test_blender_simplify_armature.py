"""Pure-Python unit tests for scripts/blender_simplify_armature.py (no Blender required)."""

import math
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import blender_simplify_armature as bsa


def _sample_rage_hierarchy() -> dict[str, str | None]:
    """Representative GTA VI RAGE ped skeleton hierarchy covering SKEL/BM/GM/MH/RB/FACIAL."""
    return {
        "SKEL_ROOT": None,
        "SKEL_Pelvis": "SKEL_ROOT",
        "BM_Pelvis": "SKEL_Pelvis",
        "GM_L01_C_Spine0_CF": "BM_Pelvis",
        "SKEL_Spine0": "SKEL_Pelvis",
        "BM_Spine0": "SKEL_Spine0",
        "SKEL_Head": "SKEL_Spine0",
        "BM_Head": "SKEL_Head",
        "FACIAL_C_Jaw": "BM_Head",
        "FB_L_Eye": "FACIAL_C_Jaw",
        "SKEL_L_Clavicle": "SKEL_Spine0",
        "BM_L_Clavicle": "SKEL_L_Clavicle",
        "BM_L_Trapezius": "BM_L_Clavicle",
        "BM_R_Trapezius": "SKEL_Spine0",
        "BM_L_Trap": "SKEL_Spine0",
        "SKEL_L_Acromion": "SKEL_L_Clavicle",
        "SKEL_L_Scapula": "SKEL_L_Clavicle",
        "SKEL_L_Collarbone": "SKEL_L_Clavicle",
        "SKEL_L_UpperArm": "SKEL_L_Clavicle",
        "MH_L_Elbow": "SKEL_L_UpperArm",
        "RB_L_ArmRoll": "SKEL_L_UpperArm",
        "GM_U01_L_Elbow_CB": "SKEL_L_UpperArm",
        "GM_U01_L_Elbow_CB.5": "SKEL_L_UpperArm",
        "GM_L01_L_Knee_CF": "SKEL_L_Foot",
        "GM_L01_L_Thigh01_CF": "SKEL_Pelvis",
        "GM_L01_L_ThighButt_CB": "SKEL_Pelvis",
        "GM_L01_C_Pelvis_LF": "SKEL_Pelvis",
        "GM_U01_L_Delt_O": "SKEL_L_Clavicle",
        "GM_U01_L_Armpit": "SKEL_Spine0",
        "GM_U01_L_Trap": "SKEL_Spine0",
        "GM_U01_L_UpperArm01_CF": "SKEL_L_UpperArm",
        "GM_U01_L_Forearm01_O": "SKEL_L_UpperArm",
        "GM_U01_L_Forearm02_CB": "SKEL_L_UpperArm",
        "GM_U01_L_Wrist_I": "SKEL_L_UpperArm",
        "GM_L01_L_Calf01_CB": "SKEL_L_Foot",
        "GM_L01_L_Calf02_CF": "SKEL_L_Foot",
        "GM_L01_L_Ankle_O": "SKEL_L_Foot",
        "GM_CULL_L_Elbow_CF": "SKEL_L_UpperArm",
        "SEC_L_Coat": "SKEL_Pelvis",
        "EarRig_L_01": "SKEL_Head",
        "EarJaw_L": "SKEL_Head",
        "SKEL_L_Foot": "SKEL_Pelvis",
        "SKEL_L_Toe0": "SKEL_L_Foot",
        "SKEL_L_Toe10": "SKEL_L_Foot",
        "SKEL_L_Toe20": "SKEL_L_Foot",
        "SKEL_R_Foot": "SKEL_Pelvis",
        "SKEL_R_Toe0": "SKEL_R_Foot",
        "SKEL_R_Toe10": "SKEL_R_Foot",
        "SKEL_R_Toe20": "SKEL_R_Foot",
        "PH_L_Hand": "SKEL_L_UpperArm",
        "PH_AccessoryParent": "SKEL_Head",
        "Watch_L_Band": "PH_AccessoryParent",
        "OH_LookTarget": "SKEL_ROOT",
        "HH_Weapon": "SKEL_L_UpperArm",
        "XH_SecondarySurface": "SKEL_ROOT",
        "Camera_Attach_Helper": "SKEL_ROOT",
        "Capsule_Offset": "SKEL_ROOT",
    }


class TestBlenderSimplifyArmature(unittest.TestCase):
    def test_parse_args_full(self):
        opts = bsa.parse_args(
            [
                "char.glb",
                "--mode",
                "helpers",
                "--duplicate",
                "--max-influences",
                "6",
                "--name",
                "Char_Clean",
                "--save",
                "out.blend",
                "--export-glb",
                "out.glb",
            ]
        )
        self.assertEqual(opts["model"], "char.glb")
        self.assertEqual(opts["mode"], "helpers")
        self.assertTrue(opts["duplicate"])
        self.assertEqual(opts["max_influences"], 6)
        self.assertEqual(opts["name"], "Char_Clean")
        self.assertEqual(opts["save"], "out.blend")
        self.assertEqual(opts["export_glb"], "out.glb")

    def test_parse_args_defaults_and_aliases(self):
        opts = bsa.parse_args([])
        self.assertIsNone(opts["model"])
        self.assertEqual(opts["mode"], "simple")
        self.assertFalse(opts["duplicate"])
        self.assertIsNone(opts["max_influences"])

        self.assertEqual(bsa.normalize_mode("SKEL"), "simple")
        self.assertEqual(bsa.normalize_mode("humanoid"), "simple")
        self.assertEqual(bsa.normalize_mode("baked-helpers"), "helpers")
        self.assertEqual(bsa.normalize_mode("simple_helpers"), "helpers")
        self.assertEqual(bsa.normalize_mode("clean"), "clean")
        self.assertEqual(bsa.normalize_mode("raw-clean"), "clean")
        self.assertEqual(bsa.normalize_mode("raw_clean"), "clean")
        self.assertEqual(bsa.normalize_mode("native-clean"), "clean")
        self.assertEqual(bsa.normalize_mode("native_clean"), "clean")
        self.assertEqual(bsa.normalize_mode("both"), "both")
        self.assertEqual(bsa.normalize_mode("all"), "both")
        self.assertEqual(bsa.default_max_influences("simple"), 4)
        self.assertEqual(bsa.default_max_influences("helpers"), 8)
        self.assertEqual(bsa.default_max_influences("clean"), 8)

    def test_parse_args_rejects_invalid(self):
        for bad in (
            ["--bogus"],
            ["--mode", "native"],
            ["--mode"],
            ["--max-influences", "0"],
            ["--max-influences", "abc"],
            ["a.glb", "b.glb"],
        ):
            with self.assertRaises(SystemExit):
                bsa.parse_args(bad)

    def test_bone_predicates_match_outfit_rs(self):
        self.assertTrue(bsa.is_simple_skel_bone("SKEL_ROOT"))
        self.assertTrue(bsa.is_simple_skel_bone("SKEL_Head"))
        self.assertTrue(bsa.is_simple_skel_bone("SKEL_L_Toe0"))
        for excluded in (
            "SKEL_L_Acromion",
            "SKEL_R_Acromion",
            "SKEL_L_Scapula",
            "SKEL_R_Scapula",
            "SKEL_L_Collarbone",
            "SKEL_R_Collarbone",
            "SKEL_L_Toe10",
            "SKEL_L_Toe20",
            "SKEL_R_Toe10",
            "SKEL_R_Toe20",
        ):
            self.assertFalse(bsa.is_simple_skel_bone(excluded))
            self.assertTrue(bsa.is_baked_helper_bone(excluded))

        for helper in ("MH_L_Elbow", "RB_L_ArmRoll", "FB_L_Eye"):
            self.assertFalse(bsa.is_simple_skel_bone(helper))
            self.assertTrue(bsa.is_baked_helper_bone(helper))

        # Gameplay/camera/holster/morph clutter dropped from helpers
        for dropped in ("BM_Head", "BM_Pelvis", "GM_L01_C_Spine0_CF", "PH_L_Hand", "OH_LookTarget", "HH_Weapon", "XH_SecondarySurface", "FACIAL_C_Jaw"):
            self.assertFalse(bsa.is_simple_skel_bone(dropped))
            self.assertFalse(bsa.is_baked_helper_bone(dropped))

        # Joint-volume GM_* helpers (elbows, knees, upper thighs, pelvis, shoulders) kept ONLY when actively skinned
        for gm_vol in (
            "GM_U01_L_Elbow_CB",
            "GM_L01_L_Knee_CF",
            "GM_L01_L_Thigh01_CF",
            "GM_L01_L_ThighButt_CB",
            "GM_L01_C_Pelvis_LF",
            "GM_U01_L_Delt_O",
            "GM_U01_L_Armpit",
            "GM_U01_L_Trap",
            "GM_U01_L_UpperArm01_CF",
            "GM_U01_L_Forearm01_O",
            "GM_U01_L_Forearm02_CB",
            "GM_U01_L_Wrist_I",
            "GM_L01_L_Calf01_CB",
            "GM_L01_L_Calf02_CF",
            "GM_L01_L_Ankle_O",
        ):
            self.assertTrue(bsa.is_gm_joint_volume_bone(gm_vol))
            self.assertTrue(bsa.is_elbow_knee_gm_bone(gm_vol))
        # Static spine morphs and GM_CULL_* are always excluded from joint-volume helpers
        for gm_excl in ("GM_L01_C_Spine0_CF", "GM_CULL_L_Elbow_CF", "GM_CULL_L_Thigh01_O"):
            self.assertFalse(bsa.is_gm_joint_volume_bone(gm_excl))
            self.assertFalse(bsa.is_baked_helper_bone(gm_excl, {gm_excl}))
        active = {"GM_U01_L_Elbow_CB", "GM_L01_L_Thigh01_CF", "GM_L01_C_Pelvis_LF", "GM_U01_L_Delt_O", "SKEL_Head"}
        self.assertTrue(bsa.is_baked_helper_bone("GM_U01_L_Elbow_CB", active))
        self.assertTrue(bsa.is_baked_helper_bone("GM_L01_L_Thigh01_CF", active))
        self.assertTrue(bsa.is_baked_helper_bone("GM_L01_C_Pelvis_LF", active))
        self.assertTrue(bsa.is_baked_helper_bone("GM_U01_L_Delt_O", active))
        self.assertFalse(bsa.is_baked_helper_bone("GM_U01_L_Elbow_CB.5", active))
        self.assertFalse(bsa.is_baked_helper_bone("GM_L01_L_Knee_CF", active))
        self.assertFalse(bsa.is_baked_helper_bone("GM_U01_L_Armpit", active))

        # BM_*_Trapezius neck/shoulder bridge kept ONLY when actively skinned
        self.assertTrue(bsa.is_bm_trapezius_bone("BM_L_Trapezius"))
        self.assertTrue(bsa.is_bm_trapezius_bone("BM_R_Trapezius"))
        self.assertFalse(bsa.is_bm_trapezius_bone("BM_L_Trap"))
        self.assertFalse(bsa.is_bm_trapezius_bone("BM_L_Clavicle"))
        self.assertFalse(bsa.is_bm_trapezius_bone("GM_U01_L_Trap"))
        self.assertTrue(bsa.is_baked_helper_bone("BM_L_Trapezius", {"BM_L_Trapezius"}))
        self.assertFalse(bsa.is_baked_helper_bone("BM_R_Trapezius", {"BM_L_Trapezius"}))

    def test_build_collapse_map_simple_mode(self):
        hier = _sample_rage_hierarchy()
        kept, old_to_kept, kept_parents = bsa.build_collapse_map(hier, "simple")

        self.assertEqual(
            set(kept),
            {
                "SKEL_ROOT",
                "SKEL_Pelvis",
                "SKEL_Spine0",
                "SKEL_Head",
                "SKEL_L_Clavicle",
                "SKEL_L_UpperArm",
                "SKEL_L_Foot",
                "SKEL_L_Toe0",
                "SKEL_R_Foot",
                "SKEL_R_Toe0",
            },
        )
        # Collapsed morphs/helpers walk up to nearest kept SKEL_* ancestor
        self.assertEqual(old_to_kept["BM_Head"], "SKEL_Head")
        self.assertEqual(old_to_kept["FACIAL_C_Jaw"], "SKEL_Head")
        self.assertEqual(old_to_kept["FB_L_Eye"], "SKEL_Head")
        self.assertEqual(old_to_kept["GM_L01_C_Spine0_CF"], "SKEL_Pelvis")
        self.assertEqual(old_to_kept["MH_L_Elbow"], "SKEL_L_UpperArm")
        self.assertEqual(old_to_kept["RB_L_ArmRoll"], "SKEL_L_UpperArm")
        self.assertEqual(old_to_kept["SKEL_L_Acromion"], "SKEL_L_Clavicle")
        # Secondary toes fold onto SKEL_{L,R}_Toe0 even though parented to Foot
        self.assertEqual(old_to_kept["SKEL_L_Toe10"], "SKEL_L_Toe0")
        self.assertEqual(old_to_kept["SKEL_L_Toe20"], "SKEL_L_Toe0")
        self.assertEqual(old_to_kept["SKEL_R_Toe10"], "SKEL_R_Toe0")
        self.assertEqual(old_to_kept["SKEL_R_Toe20"], "SKEL_R_Toe0")
        # Kept hierarchy preserved cleanly
        self.assertIsNone(kept_parents["SKEL_ROOT"])
        self.assertEqual(kept_parents["SKEL_Head"], "SKEL_Spine0")

    def test_build_collapse_map_helpers_mode(self):
        hier = _sample_rage_hierarchy()
        active_bones = {
            "SKEL_Head",
            "MH_L_Elbow",
            "GM_U01_L_Elbow_CB",
            "GM_L01_L_Knee_CF",
            "GM_L01_L_Thigh01_CF",
            "GM_L01_L_ThighButt_CB",
            "GM_L01_C_Pelvis_LF",
            "GM_U01_L_Delt_O",
            "GM_U01_L_Armpit",
            "GM_U01_L_Trap",
            "GM_U01_L_UpperArm01_CF",
            "GM_U01_L_Forearm01_O",
            "GM_U01_L_Forearm02_CB",
            "GM_U01_L_Wrist_I",
            "GM_L01_L_Calf01_CB",
            "GM_L01_L_Calf02_CF",
            "GM_L01_L_Ankle_O",
            "GM_CULL_L_Elbow_CF",
            "BM_L_Trapezius",
        }
        kept, old_to_kept, kept_parents = bsa.build_collapse_map(
            hier,
            "helpers",
            active_bones=active_bones,
        )
        kept_set = set(kept)

        # BM_* (except active BM_*_Trapezius), non-volume GM_*, GM_CULL_*, unskinned GM duplicates, and gameplay clutter removed
        for removed in (
            "BM_Head",
            "BM_Pelvis",
            "BM_L_Clavicle",
            "BM_R_Trapezius",
            "BM_L_Trap",
            "GM_L01_C_Spine0_CF",
            "GM_U01_L_Elbow_CB.5",
            "GM_CULL_L_Elbow_CF",
            "PH_L_Hand",
            "OH_LookTarget",
            "HH_Weapon",
            "XH_SecondarySurface",
            "Camera_Attach_Helper",
            "Capsule_Offset",
            "FACIAL_C_Jaw",
        ):
            self.assertNotIn(removed, kept_set)

        # SKEL_*, MH_*, RB_*, FB_*, active BM_*_Trapezius, and actively skinned joint-volume GM_* helpers kept
        for bone in (
            "FB_L_Eye",
            "MH_L_Elbow",
            "RB_L_ArmRoll",
            "SKEL_L_Acromion",
            "SKEL_L_Toe10",
            "BM_L_Trapezius",
            "GM_U01_L_Elbow_CB",
            "GM_L01_L_Knee_CF",
            "GM_L01_L_Thigh01_CF",
            "GM_L01_L_ThighButt_CB",
            "GM_L01_C_Pelvis_LF",
            "GM_U01_L_Delt_O",
            "GM_U01_L_Armpit",
            "GM_U01_L_Trap",
            "GM_U01_L_UpperArm01_CF",
            "GM_U01_L_Forearm01_O",
            "GM_U01_L_Forearm02_CB",
            "GM_U01_L_Wrist_I",
            "GM_L01_L_Calf01_CB",
            "GM_L01_L_Calf02_CF",
            "GM_L01_L_Ankle_O",
        ):
            self.assertIn(bone, kept_set)
            self.assertEqual(old_to_kept[bone], bone)

        # BM_L_Trapezius reparents past collapsed BM_L_Clavicle straight onto SKEL_L_Clavicle
        self.assertEqual(kept_parents["BM_L_Trapezius"], "SKEL_L_Clavicle")
        # FB_L_Eye reparents past collapsed FACIAL_C_Jaw + BM_Head straight onto SKEL_Head
        self.assertEqual(kept_parents["FB_L_Eye"], "SKEL_Head")
        self.assertEqual(old_to_kept["BM_Head"], "SKEL_Head")
        self.assertEqual(old_to_kept["GM_L01_C_Spine0_CF"], "SKEL_Pelvis")
        self.assertEqual(old_to_kept["GM_U01_L_Elbow_CB.5"], "SKEL_L_UpperArm")
        self.assertEqual(old_to_kept["PH_L_Hand"], "SKEL_L_UpperArm")

    def test_build_collapse_map_clean_mode(self):
        hier = _sample_rage_hierarchy()
        # Watch_L_Band is actively skinned and sits under PH_AccessoryParent -> both must be kept!
        active_bones = {"SKEL_Head", "Watch_L_Band"}
        kept, old_to_kept, kept_parents = bsa.build_collapse_map(
            hier,
            "clean",
            active_bones=active_bones,
        )
        kept_set = set(kept)

        # Zero-weight gameplay/camera/holster clutter is stripped
        for removed in (
            "PH_L_Hand",
            "OH_LookTarget",
            "HH_Weapon",
            "XH_SecondarySurface",
            "Camera_Attach_Helper",
            "Capsule_Offset",
        ):
            self.assertNotIn(removed, kept_set)

        # Full native deform/morph rig stays intact (including BM_*, GM_*, FACIAL_*, SEC_*, EarRig_*, EarJaw_*)
        for bone in (
            "SKEL_ROOT",
            "BM_Pelvis",
            "BM_Head",
            "GM_L01_C_Spine0_CF",
            "GM_U01_L_Elbow_CB.5",
            "MH_L_Elbow",
            "RB_L_ArmRoll",
            "FB_L_Eye",
            "FACIAL_C_Jaw",
            "SEC_L_Coat",
            "EarRig_L_01",
            "EarJaw_L",
            "Watch_L_Band",
            "PH_AccessoryParent",  # kept via ancestor closure for Watch_L_Band
        ):
            self.assertIn(bone, kept_set)
            self.assertEqual(old_to_kept[bone], bone)

        # Original native parent chains remain untouched (no reparenting across BM_Head / FACIAL_C_Jaw)
        self.assertEqual(kept_parents["FB_L_Eye"], "FACIAL_C_Jaw")
        self.assertEqual(kept_parents["FACIAL_C_Jaw"], "BM_Head")
        self.assertEqual(kept_parents["Watch_L_Band"], "PH_AccessoryParent")
        self.assertEqual(kept_parents["PH_AccessoryParent"], "SKEL_Head")

    def test_build_collapse_map_rejects_non_humanoid(self):
        with self.assertRaises(ValueError):
            bsa.build_collapse_map({"chassis": None, "wheel_lf": "chassis"}, "simple")
        with self.assertRaises(ValueError):
            bsa.build_collapse_map({}, "helpers")

    def test_merge_vertex_weights_sums_limits_and_normalizes(self):
        old_to_kept = {
            "BM_Head": "SKEL_Head",
            "FACIAL_C_Jaw": "SKEL_Head",
            "SKEL_Head": "SKEL_Head",
            "B1": "K1",
            "B2": "K2",
            "B3": "K3",
            "B4": "K4",
            "B5": "K5",
        }
        # Colliding influences on SKEL_Head sum together cleanly
        merged = bsa.merge_vertex_weights(
            [("BM_Head", 0.3), ("FACIAL_C_Jaw", 0.2), ("SKEL_Head", 0.1), ("B1", 0.4)],
            old_to_kept,
            max_influences=4,
        )
        self.assertEqual(len(merged), 2)
        self.assertEqual(merged[0][0], "SKEL_Head")
        self.assertAlmostEqual(merged[0][1], 0.6, places=6)
        self.assertEqual(merged[1][0], "K1")
        self.assertAlmostEqual(merged[1][1], 0.4, places=6)

        # Top-4 limit drops smallest weight and renormalizes sum to 1.0
        top4 = bsa.merge_vertex_weights(
            [("B1", 0.5), ("B2", 0.2), ("B3", 0.15), ("B4", 0.1), ("B5", 0.05)],
            old_to_kept,
            max_influences=4,
        )
        self.assertEqual([n for n, _ in top4], ["K1", "K2", "K3", "K4"])
        self.assertAlmostEqual(sum(w for _, w in top4), 1.0, places=6)

        # Top-8 limit preserves all 5
        top8 = bsa.merge_vertex_weights(
            [("B1", 0.5), ("B2", 0.2), ("B3", 0.15), ("B4", 0.1), ("B5", 0.05)],
            old_to_kept,
            max_influences=8,
        )
        self.assertEqual(len(top8), 5)
        self.assertAlmostEqual(sum(w for _, w in top8), 1.0, places=6)

        # Fallback when all weights are zero
        fb = bsa.merge_vertex_weights([("BM_Head", 0.0)], old_to_kept, max_influences=4, fallback_bone="SKEL_ROOT")
        self.assertEqual(fb, [("SKEL_ROOT", 1.0)])

    def test_orthonormalize_columns_unit_scale_and_right_handed(self):
        # Scaled and sheared basis vectors
        ex, ey, ez = bsa.orthonormalize_columns((2.0, 0.0, 0.0), (0.6, 1.5, 0.0))
        for vec in (ex, ey, ez):
            self.assertAlmostEqual(math.sqrt(bsa._dot3(vec, vec)), 1.0, places=6)
        self.assertAlmostEqual(bsa._dot3(ex, ey), 0.0, places=6)
        self.assertAlmostEqual(bsa._dot3(ex, ez), 0.0, places=6)
        self.assertAlmostEqual(bsa._dot3(ey, ez), 0.0, places=6)
        # Right-handed (det = +1)
        det = bsa._dot3(bsa._cross3(ex, ey), ez)
        self.assertAlmostEqual(det, 1.0, places=6)

        # Degenerate collinear vectors still produce a valid orthonormal frame
        ex2, ey2, ez2 = bsa.orthonormalize_columns((0.0, 0.0, 0.0), (1.0, 0.0, 0.0))
        self.assertAlmostEqual(bsa._dot3(bsa._cross3(ex2, ey2), ez2), 1.0, places=6)

    def test_variant_export_path(self):
        self.assertEqual(bsa.variant_export_path("out/char.glb", "simple"), "out/char_simple.glb")
        self.assertEqual(bsa.variant_export_path("out/char.glb", "helpers"), "out/char_helpers.glb")

    def test_pruned_gm_proximity_collapse_matches_outfit_rs(self):
        # Verify cosmetic MH_* anchors are excluded while RB_* and anatomical MH_* are eligible
        self.assertTrue(bsa.is_anatomical_deform_helper("RB_L_Wrist03"))
        self.assertTrue(bsa.is_anatomical_deform_helper("MH_L_HipSide"))
        self.assertTrue(bsa.is_anatomical_deform_helper("MH_RibMid"))
        for cosmetic in (
            "MH_L_BeltLoop",
            "MH_L_Bracelet03",
            "MH_Necklace_Neck",
            "MH_C_PenisBase",
            "MH_L_Testicle",
        ):
            self.assertFalse(bsa.is_anatomical_deform_helper(cosmetic))

        hier = {
            "SKEL_ROOT": None,
            "SKEL_Spine0": "SKEL_ROOT",
            "SKEL_Spine3": "SKEL_Spine0",
            "RB_L_Thigh03": "SKEL_ROOT",
            "MH_L_HipSide": "SKEL_Spine0",
            "MH_L_BeltLoop": "SKEL_Spine0",
            "MH_L_Teres": "SKEL_Spine3",
            "MH_RibMid": "SKEL_Spine3",
            "GM_L01_L_Thigh02_O": "RB_L_Thigh03",
            "GM_L01_C_Spine0_L": "SKEL_Spine0",
            "GM_U01_C_Spine3_CB": "SKEL_Spine3",
            "GM_U01_C_Spine0_CF": "SKEL_Spine3",
        }
        heads = {
            "SKEL_ROOT": (0.0, 0.0, 0.0),
            "SKEL_Spine0": (0.0, 0.0, 1.00),
            "SKEL_Spine3": (0.0, 0.0, 1.30),
            "RB_L_Thigh03": (0.10, 0.0, 0.60),
            "MH_L_HipSide": (0.16, 0.0, 0.98),
            "MH_L_BeltLoop": (0.15, 0.0, 1.01),
            "MH_L_Teres": (0.05, 0.08, 1.32),
            "MH_RibMid": (0.0, 0.02, 1.32),
            "GM_L01_L_Thigh02_O": (0.14, 0.0, 0.64),
            "GM_L01_C_Spine0_L": (0.15, 0.0, 1.02),
            "GM_U01_C_Spine3_CB": (0.0, 0.08, 1.32),
            "GM_U01_C_Spine0_CF": (0.0, 0.02, 1.00),
        }
        _kept, old_to_kept, _parents = bsa.build_collapse_map(
            hier, "helpers", active_bones=set(hier.keys()), bone_heads=heads
        )
        self.assertEqual(old_to_kept["GM_L01_L_Thigh02_O"], "RB_L_Thigh03")
        self.assertEqual(old_to_kept["GM_L01_C_Spine0_L"], "MH_L_HipSide")
        self.assertEqual(old_to_kept["GM_U01_C_Spine3_CB"], "MH_RibMid")
        self.assertEqual(old_to_kept["GM_U01_C_Spine0_CF"], "SKEL_Spine0")
        self.assertEqual(bsa.variant_export_path("out/char", "simple"), "out/char_simple.glb")


if __name__ == "__main__":
    unittest.main()
