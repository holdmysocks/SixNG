"""Unit tests for pure-Python helpers in scripts/blender_hair_curves.py."""

import os
import sys
import unittest

sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(__file__), "..")))
import blender_hair_curves as bhc


class TestBlenderHairCurvesHelpers(unittest.TestCase):
    def test_is_skin_mesh_name_filters_non_skin_parts(self):
        self.assertTrue(bhc.is_skin_mesh_name("cs_vicki_head_fr1_cau_000_m_full/geom00_0"))
        self.assertTrue(bhc.is_skin_mesh_name("crm_bear_blackamerican_m_00_body_00/geom00_0"))
        self.assertTrue(bhc.is_skin_mesh_name("crm_bear_blackamerican_m_00_head_00/geom00_0"))
        self.assertTrue(bhc.is_skin_mesh_name("crb_eagle_bald_m_00_body_00/geom00_0"))

        self.assertFalse(bhc.is_skin_mesh_name("crb_eagle_bald_m_00_head_feather_00/geom00_0"))
        self.assertFalse(bhc.is_skin_mesh_name("crb_eagle_bald_m_00_feather_00/geom00_0"))
        self.assertFalse(bhc.is_skin_mesh_name("crm_bear_blackamerican_m_00_eye_00/geom00_0"))
        self.assertFalse(bhc.is_skin_mesh_name("crm_bear_blackamerican_m_00_teeth_00/geom00_0"))
        self.assertFalse(bhc.is_skin_mesh_name("crb_eagle_bald_m_00_tongue_00/geom00_0"))
        self.assertFalse(bhc.is_skin_mesh_name("cs_vicki_head_fr1_cau_000_m_eyes_full/geom00_0"))
        self.assertFalse(bhc.is_skin_mesh_name("Icosphere"))

    def test_scalp_hair_stays_bone_parented_while_facial_hair_uses_surface_deform(self):
        native_arm = {"SKEL_Spine3", "SKEL_Head", "BM_Head", "EarRig_L_Top"}
        simple_arm = {"SKEL_Spine3", "SKEL_Head"}
        # Scalp hair stays rigidly parented to BM_Head / SKEL_Head
        scalp = {"slot": "hair", "bones": ["EarRig_L_Top", "SKEL_Head"]}
        self.assertFalse(bhc.is_surface_deform_piece(scalp, ["EarRig_L_Top", "SKEL_Head"], native_arm))
        self.assertEqual(bhc.pick_bone_name(scalp, native_arm), "BM_Head")
        self.assertEqual(bhc.pick_bone_name(scalp, simple_arm), "SKEL_Head")

        # Facial hair (brows, lashes, beard) uses Deform Curves on Surface so
        # head shape keys (blinking, brow expressions, jaw open) deform strands.
        for slot in ("brows", "lashes", "beard"):
            ex = {"slot": slot, "bones": ["BM_Head"]}
            self.assertTrue(bhc.is_surface_deform_piece(ex, ["BM_Head"], native_arm))
            self.assertTrue(bhc.is_surface_deform_piece(ex, [], set()))
            self.assertIsNone(bhc.pick_bone_name(ex, native_arm))
            self.assertIsNone(bhc.pick_bone_name(ex, simple_arm))

    def test_animal_fur_and_human_body_hair_use_surface_deform(self):
        bear_arm = {"SKEL_Pelvis", "SKEL_Spine2", "SKEL_Head", "SKEL_L_UpperArm_REV", "SKEL_L_Thigh"}
        fur_body = {"slot": "fur body", "bones": ["SKEL_Pelvis", "SKEL_Spine2", "SKEL_Head", "SKEL_L_UpperArm_REV"]}
        self.assertTrue(bhc.is_surface_deform_piece(fur_body, fur_body["bones"], bear_arm))
        self.assertIsNone(bhc.pick_bone_name(fur_body, bear_arm))

        fur_head = {"slot": "fur head", "bones": ["SKEL_Head", "FACIAL_C_Snout"]}
        self.assertTrue(bhc.is_surface_deform_piece(fur_head, ["SKEL_Head"], bear_arm))
        self.assertIsNone(bhc.pick_bone_name(fur_head, bear_arm))

        # Standalone animal groom export (`sixng grooms --full`, no slot)
        standalone_fur = {"bones": ["SKEL_Pelvis", "SKEL_Spine2", "SKEL_Head"]}
        self.assertTrue(bhc.is_surface_deform_piece(standalone_fur, standalone_fur["bones"], bear_arm))
        self.assertIsNone(bhc.pick_bone_name(standalone_fur, bear_arm))

        # Human multi-bone body hair / leg hair
        human_arm = {"SKEL_Pelvis", "SKEL_Spine3", "SKEL_Head", "BM_Head", "BM_L_Forearm", "MH_R_Butt"}
        body_hair = {"slot": "body hair", "bones": ["BM_L_Forearm", "SKEL_Spine3"]}
        leg_hair = {"slot": "leghairfull", "bones": ["MH_R_Butt", "SKEL_Pelvis"]}
        self.assertTrue(bhc.is_surface_deform_piece(body_hair, body_hair["bones"], human_arm))
        self.assertTrue(bhc.is_surface_deform_piece(leg_hair, leg_hair["bones"], human_arm))
        self.assertIsNone(bhc.pick_bone_name(body_hair, human_arm))
        self.assertIsNone(bhc.pick_bone_name(leg_hair, human_arm))

    def test_garment_fur_pieces_route_to_surface_deform_and_match_placeholder(self):
        human_arm = {"SKEL_Pelvis", "SKEL_Spine3", "SKEL_Head", "BM_Head", "BM_pelvis"}
        # Explicit `garment_fur: True` tag (new CLI exports)
        tail = {
            "slot": "beltattachment",
            "placeholder": "belt_mr1_000_full",
            "surface_mesh": "belt_mr1_000_full",
            "garment_fur": True,
            "bones": ["BM_pelvis"],
        }
        self.assertTrue(bhc.is_garment_fur_piece(tail))
        self.assertTrue(bhc.is_surface_deform_piece(tail, ["BM_pelvis"], human_arm))
        self.assertIsNone(bhc.pick_bone_name(tail, human_arm))

        # Backwards-compatible detection for older `.hair.glb` exports lacking `garment_fur`
        legacy_costume = {
            "slot": "costume",
            "placeholder": "costume_mr1_001_full",
            "bones": ["BM_Head", "BM_Spine3"],
        }
        self.assertTrue(bhc.is_garment_fur_piece(legacy_costume))
        self.assertTrue(bhc.is_surface_deform_piece(legacy_costume, ["BM_Head"], human_arm))
        self.assertIsNone(bhc.pick_bone_name(legacy_costume, human_arm))

        # Scalp hair is never treated as garment fur
        scalp = {"slot": "hair", "placeholder": "hair_mr1_000_full", "bones": ["BM_Head"]}
        self.assertFalse(bhc.is_garment_fur_piece(scalp))
        self.assertFalse(bhc.is_surface_deform_piece(scalp, ["BM_Head"], human_arm))

        # Placeholder matching covers exact, /geom00_0, .001 suffix, and _full stem
        self.assertTrue(bhc.matches_surface_placeholder("belt_mr1_000_full/geom00_0", "belt_mr1_000_full"))
        self.assertTrue(bhc.matches_surface_placeholder("belt_mr1_000_full.001", "belt_mr1_000_full"))
        self.assertTrue(bhc.matches_surface_placeholder("belt_mr1_000/geom00_0", "belt_mr1_000_full"))
        self.assertFalse(bhc.matches_surface_placeholder("costume_mr1_001_full/geom00_0", "belt_mr1_000_full"))

    def test_packed_tri_uvs_are_disjoint_and_in_unit_square(self):
        # 20 triangles in a 4x4 grid (32 slots): every triangle must lie strictly
        # inside [0, 1]^2 with positive area and disjoint bounding boxes / cells.
        grid_n = 4
        tris = [bhc.packed_tri_uvs(i, grid_n) for i in range(20)]
        for a, b, c in tris:
            for u, v in (a, b, c):
                self.assertGreater(u, 0.0)
                self.assertLess(u, 1.0)
                self.assertGreater(v, 0.0)
                self.assertLess(v, 1.0)
            area2 = abs((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]))
            self.assertGreater(area2, 1e-4)
        # Upper and lower triangles in cell 0 must lie on opposite sides of the cell diagonal u + v = 1/grid_n
        diag = 1.0 / grid_n
        lo, hi = tris[0], tris[1]
        self.assertTrue(all(u + v < diag - 1e-6 for u, v in lo))
        self.assertTrue(all(u + v > diag + 1e-6 for u, v in hi))

    def test_in_scene_hair_mesh_detection_extras_and_case_selection(self):
        self.assertTrue(
            bhc.is_imported_hair_mesh_extras(
                {"points_per_strand": 4, "slot": "brows", "strands": 757}
            )
        )
        self.assertFalse(bhc.is_imported_hair_mesh_extras({"points_per_strand": 1, "slot": "brows"}))
        self.assertFalse(bhc.is_imported_hair_mesh_extras({"slot": "brows"}))
        self.assertFalse(bhc.is_imported_hair_mesh_extras({}))

        ex = bhc.extract_extras_from_custom_props(
            {
                "slot": "brows",
                "bones": '["BM_Head", "SKEL_Head"]',
                "points_per_strand": 4.0,
                "garment_fur": 1,
                "guides": 0,
                "head_uv_set": 2,
            }
        )
        self.assertEqual(ex["bones"], ["BM_Head", "SKEL_Head"])
        self.assertEqual(ex["points_per_strand"], 4)
        self.assertTrue(ex["garment_fur"])
        self.assertFalse(ex["guides"])
        self.assertEqual(ex["head_uv_set"], 2)

        # Case A / B / C / headless selection matrix
        self.assertEqual(bhc.select_in_scene_hair_mode(["m1"], ["c1"], True), "convert_meshes")
        self.assertEqual(bhc.select_in_scene_hair_mode(["m1"], [], False), "convert_meshes")
        self.assertEqual(bhc.select_in_scene_hair_mode([], ["c1"], False), "rebind_curves")
        self.assertEqual(bhc.select_in_scene_hair_mode([], [], True), "pick_file")
        self.assertEqual(bhc.select_in_scene_hair_mode([], [], False), "usage")

    def test_parse_args_supports_armature_and_zero_args(self):
        empty = bhc.parse_args([])
        self.assertEqual(empty["hair"], [])
        self.assertIsNone(empty["model"])
        self.assertIsNone(empty["armature"])
        self.assertTrue(empty["surface_deform"])
        self.assertFalse(empty["physics"])

        full = bhc.parse_args(
            ["a.hair.glb", "b.hair.glb", "--model", "char.glb", "--armature", "Arm_A", "--no-surface-deform", "--physics", "--save", "out.blend"]
        )
        self.assertEqual(full["hair"], ["a.hair.glb", "b.hair.glb"])
        self.assertEqual(full["model"], "char.glb")
        self.assertEqual(full["armature"], "Arm_A")
        self.assertFalse(full["surface_deform"])
        self.assertTrue(full["physics"])
        self.assertEqual(full["save"], "out.blend")

        with self.assertRaises(SystemExit):
            bhc.parse_args(["--unknown-flag"])

    def test_physics_helpers_pin_weights_eligibility_and_guide_pairing(self):
        self.assertEqual(bhc.compute_pin_weights(0), [])
        self.assertEqual(bhc.compute_pin_weights(4), [1.0, 0.5, 0.0, 0.0])
        self.assertEqual(bhc.compute_pin_weights(6), [1.0, 0.75, 0.0, 0.0, 0.0, 0.0])
        w30 = bhc.compute_pin_weights(30)
        self.assertEqual(len(w30), 30)
        self.assertEqual(w30[:4], [1.0, 0.75, 0.25, 0.0])
        self.assertTrue(all(w == 0.0 for w in w30[3:]))

        self.assertTrue(bhc.is_physics_eligible_piece({"slot": "hair"}, 30, True))
        self.assertFalse(bhc.is_physics_eligible_piece({"slot": "hair"}, 30, False))
        self.assertFalse(bhc.is_physics_eligible_piece({"slot": "hair", "guides": True}, 30, True))
        self.assertFalse(bhc.is_physics_eligible_piece({"slot": "hair"}, 3, True))
        for slot in ("brows", "lashes", "beard"):
            self.assertFalse(bhc.is_physics_eligible_piece({"slot": slot}, 8, True))

        pairs = bhc.pair_dense_with_guides(
            [
                ("hair_0", {"slot": "hair", "groom": "aaa"}),
                ("hair_0_guides", {"slot": "hair", "groom": "aaa", "guides": True}),
                ("hair_alt", {"slot": "hair", "groom": "bbb"}),
                ("custom_guides", {"slot": "hair", "groom": "bbb", "guides": True}),
                ("brows_0", {"slot": "brows", "groom": "ccc"}),
            ]
        )
        self.assertEqual(pairs["hair_0"], "hair_0_guides")
        self.assertEqual(pairs["hair_alt"], "custom_guides")
        self.assertNotIn("brows_0", pairs)

    def test_compute_guide_bindings_single_guide_clump_lock_and_smooth_idw(self):
        guide_roots = [(0.0, 0.0, 1.0), (0.10, 0.0, 1.0), (0.0, 0.10, 1.0), (0.10, 0.10, 1.0)]
        # Mode-16 single-guide lock (e.g. dreadlocks): clump in 1..=4 locks each strand to its guide
        dense_roots = [(0.005, 0.0, 1.0), (0.095, 0.002, 1.0), (0.001, 0.098, 1.0)]
        clumps = [1, 2, 3]
        g0, g1, g2, w = bhc.compute_guide_bindings(dense_roots, clumps, guide_roots, 5, 5)
        self.assertEqual(len(g0), 15)
        self.assertEqual(g0[0:5], [0, 1, 2, 3, 4])
        self.assertEqual(g0[5:10], [5, 6, 7, 8, 9])
        self.assertEqual(g0[10:15], [10, 11, 12, 13, 14])
        self.assertEqual(w, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0])

        # Scattered hair (clump=0): top-3 nearest guides with normalized IDW weights + CV remapping (k_dense=3 -> k_guide=5)
        g0, g1, g2, w = bhc.compute_guide_bindings([(0.05, 0.01, 1.0)], [0], guide_roots, 3, 5)
        self.assertEqual(len(g0), 3)
        self.assertAlmostEqual(w[0] + w[1] + w[2], 1.0, places=6)
        self.assertGreater(w[0], 0.0)
        self.assertGreater(w[1], 0.0)
        # CV endpoints map 0 -> 0, 1 -> 2, 2 -> 4 modulo k_guide=5
        self.assertEqual([v % 5 for v in g0], [0, 2, 4])
        self.assertEqual([v % 5 for v in g1], [0, 2, 4])
        self.assertEqual([v % 5 for v in g2], [0, 2, 4])

    def test_sim_guide_ribbon_geometry_and_strided_bindings(self):
        strands = [
            [(0.0, 0.0, 1.0), (0.05, 0.0, 0.95), (0.10, 0.0, 0.90), (0.15, 0.0, 0.85)],
            [(0.0, 0.0, 1.0), (0.0, 0.0, 0.90), (0.0, 0.0, 0.80), (0.0, 0.0, 0.70)],
        ]
        verts, faces = bhc.build_sim_guide_ribbon_geometry(strands, width=0.002)
        # 2 guides x 4 CVs x 2 ribbon edges = 16 verts; 2 guides x 3 quads = 6 faces
        self.assertEqual(len(verts), 16)
        self.assertEqual(len(faces), 6)
        # Spine vertices sit at even indices and match input points verbatim; extruded twins sit 2 mm away
        for gi, s in enumerate(strands):
            for j, pt in enumerate(s):
                v_spine = verts[(gi * 4 + j) * 2]
                v_twin = verts[(gi * 4 + j) * 2 + 1]
                self.assertEqual(v_spine, pt)
                d = ((v_twin[0] - v_spine[0]) ** 2 + (v_twin[1] - v_spine[1]) ** 2 + (v_twin[2] - v_spine[2]) ** 2) ** 0.5
                self.assertAlmostEqual(d, 0.002, places=6)
        # Every face is a valid 4-vertex quad referencing distinct indices
        for f in faces:
            self.assertEqual(len(f), 4)
            self.assertEqual(len(set(f)), 4)
            self.assertTrue(all(0 <= idx < len(verts) for idx in f))

        # `vert_stride=2` maps dense strands directly onto even spine vertex indices
        g0, g1, g2, w = bhc.compute_guide_bindings(
            [(0.001, 0.0, 1.0)], [1], [(0.0, 0.0, 1.0), (0.1, 0.0, 1.0)], 4, 4, vert_stride=2
        )
        self.assertEqual(g0, [0, 2, 4, 6])
        self.assertEqual(g1, [0, 2, 4, 6])
        self.assertEqual(g2, [0, 2, 4, 6])
        self.assertEqual(w, [1.0, 0.0, 0.0])


if __name__ == "__main__":
    unittest.main()
