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


if __name__ == "__main__":
    unittest.main()
