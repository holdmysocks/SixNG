"""Pure-Python unit tests for scripts/blender_raw_materials.py (no Blender required)."""

import json
import os
import struct
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import blender_raw_materials as brm


def _write_fake_glb(path: Path, doc: dict) -> None:
    payload = json.dumps(doc).encode("utf-8")
    pad = (4 - (len(payload) % 4)) % 4
    payload += b" " * pad
    total_len = 12 + 8 + len(payload)
    with open(path, "wb") as f:
        f.write(b"glTF")
        f.write(struct.pack("<II", 2, total_len))
        f.write(struct.pack("<I", len(payload)))
        f.write(b"JSON")
        f.write(payload)


class TestBlenderRawMaterials(unittest.TestCase):
    def test_parse_args_full_and_defaults(self):
        d = brm.parse_args([])
        self.assertIsNone(d["model"])
        self.assertIsNone(d["raw_dir"])
        self.assertFalse(d["keep_baked_albedo"])
        self.assertTrue(d["directx_flip"])
        self.assertIsNone(d["materials"])
        self.assertIsNone(d["save"])
        self.assertIsNone(d["export_glb"])

        opts = brm.parse_args(
            [
                "char.glb",
                "--raw-dir",
                "custom_raw",
                "--keep-baked-albedo",
                "--no-directx-flip",
                "--materials",
                "head|eye",
                "--save",
                "out.blend",
                "--export-glb",
                "out.glb",
            ]
        )
        self.assertEqual(opts["model"], "char.glb")
        self.assertEqual(opts["raw_dir"], "custom_raw")
        self.assertTrue(opts["keep_baked_albedo"])
        self.assertFalse(opts["directx_flip"])
        self.assertEqual(opts["materials"], "head|eye")
        self.assertEqual(opts["save"], "out.blend")
        self.assertEqual(opts["export_glb"], "out.glb")

    def test_parse_args_rejects_invalid(self):
        for bad in (["--unknown"], ["--raw-dir"], ["--materials"], ["--save"], ["--export-glb"], ["a.glb", "b.glb"]):
            with self.assertRaises(SystemExit):
                brm.parse_args(bad)

    def test_parse_material_key_normalizes_glb_and_manifest_formats(self):
        self.assertEqual(
            brm.parse_material_key("sample_head_full/shader00_379efcef"),
            ("sample_head_full", 0, "379efcef"),
        )
        self.assertEqual(
            brm.parse_material_key("shader_0_379efcef"),
            (None, 0, "379efcef"),
        )
        self.assertEqual(
            brm.parse_material_key("sample_jacket/shader01_1C43A65B.002"),
            ("sample_jacket", 1, "1c43a65b"),
        )
        self.assertEqual(
            brm.parse_material_key("untagged_material"),
            (None, None, None),
        )

    def test_classify_shader_family_all_four_families(self):
        # Eyes & eye caps
        self.assertEqual(brm.classify_shader_family("ped_standard_eye", "89a1cf72"), ("ped_eye", False))
        self.assertEqual(brm.classify_shader_family("ped_standard_eye_cap", "b6eb4f9a"), ("ped_eye", True))
        self.assertEqual(brm.classify_shader_family(None, "0b220a0d"), ("ped_eye", True))
        self.assertEqual(
            brm.classify_shader_family(None, None, {"eye_spec": {"kind": "cap"}}),
            ("ped_eye", True),
        )

        # Ped skin & head
        self.assertEqual(brm.classify_shader_family("ped_standard_skin", "210fbc6a"), ("ped_skin", False))
        self.assertEqual(brm.classify_shader_family("ped_standard_head", "379efcef"), ("ped_skin", False))
        self.assertEqual(brm.classify_shader_family(None, None, {"skin_spec": {"f0": 0.028}}), ("ped_skin", False))

        # MUV clothing / masks / jewellery
        self.assertEqual(brm.classify_shader_family("ped_standard_muv", "d5ed50f4"), ("muv", False))
        self.assertEqual(brm.classify_shader_family("ped_standard_muv_cutout", "c78a3e26"), ("muv", False))
        self.assertEqual(brm.classify_shader_family("ped_standard_muv_alpha", "1c43a65b"), ("muv", False))
        self.assertEqual(brm.classify_shader_family(None, None, {"ped_tint": {}}), ("muv", False))

        # Standard PBR (standard*, ped_standard*, prop_*, weapon_standard*, 2lyr)
        self.assertEqual(brm.classify_shader_family("standard", "11223344"), ("standard_pbr", False))
        self.assertEqual(brm.classify_shader_family("ped_standard_secmo", "84af5c61"), ("standard_pbr", False))
        self.assertEqual(brm.classify_shader_family("prop_batch", "55667788"), ("standard_pbr", False))
        self.assertEqual(brm.classify_shader_family("weapon_standard", "99aabbcc"), ("standard_pbr", False))
        self.assertEqual(brm.classify_shader_family("standard_2lyr", "ddeeff00"), ("standard_pbr", False))

        # Group names match exact specification
        self.assertEqual(brm.group_name_for_family("standard_pbr"), "SixNG_Raw_StandardPBR")
        self.assertEqual(brm.group_name_for_family("muv"), "SixNG_Raw_MUV")
        self.assertEqual(brm.group_name_for_family("ped_skin"), "SixNG_Raw_PedSkin")
        self.assertEqual(brm.group_name_for_family("ped_eye"), "SixNG_Raw_PedEye")

    def test_extract_skin_params_from_extras(self):
        p = brm.extract_skin_params(
            {
                "skin_spec": {
                    "f0": 0.028,
                    "occlusion": {"strength": 1.0},
                    "translucency": {
                        "bias": 0.15,
                        "profile": {"radii_mm": [1.5, 0.3, 0.15]},
                    },
                }
            }
        )
        self.assertAlmostEqual(p["f0"], 0.028, places=5)
        self.assertAlmostEqual(p["occlusion_strength"], 1.0, places=5)
        self.assertAlmostEqual(p["translucency_bias"], 0.15, places=5)
        self.assertAlmostEqual(p["sss_radius"][0], 1.0, places=5)
        self.assertAlmostEqual(p["sss_radius"][1], 0.2, places=5)
        self.assertAlmostEqual(p["sss_radius"][2], 0.1, places=5)

        defaults = brm.extract_skin_params({})
        self.assertAlmostEqual(defaults["f0"], 0.04, places=5)
        self.assertAlmostEqual(defaults["occlusion_strength"], 0.0, places=5)

    def test_manifest_and_glb_resolution_prefers_png_skips_stubs_and_finds_asset_material(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            raw_base = root / "raw_textures" / "base"
            ttpf_dir = root / "textures" / "ttpf"
            raw_base.mkdir(parents=True)
            ttpf_dir.mkdir(parents=True)

            # Create dummy texture files
            for name in (
                "1111111111111111.png",
                "1111111111111111.dds",
                "2222222222222222.png",
                "3333333333333333.png",
                "4444444444444444.png",
                "5555555555555555.png",
                "5d7a3a87cc19967d.png",  # placeholder stub must be skipped
            ):
                (raw_base / name).write_bytes(b"PNG")
            (ttpf_dir / "6666666666666666_muv_mr.png").write_bytes(b"PNG")
            (raw_base / "6666666666666666.png").write_bytes(b"PNG")

            manifest = {
                "version": 1,
                "files": 6,
                "entries": [
                    {
                        "category": "base",
                        "file": "base/1111111111111111.dds",
                        "hash": "1111111111111111",
                        "material": "shader_0_d5ed50f4",
                        "part": "mask_test",
                        "slot": "diffusetex",
                        "width": 1024,
                        "height": 1024,
                    },
                    {
                        "category": "base",
                        "file": "base/1111111111111111.png",
                        "hash": "1111111111111111",
                        "material": "shader_0_d5ed50f4",
                        "part": "mask_test",
                        "slot": "diffusetex",
                        "width": 1024,
                        "height": 1024,
                    },
                    {
                        "category": "base",
                        "file": "base/2222222222222222.png",
                        "hash": "2222222222222222",
                        "material": "shader_0_d5ed50f4",
                        "part": "mask_test",
                        "slot": "speculartex",
                        "width": 512,
                        "height": 512,
                    },
                    {
                        "category": "base",
                        "file": "base/3333333333333333.png",
                        "hash": "3333333333333333",
                        "material": "shader_0_d5ed50f4",
                        "part": "mask_test",
                        "slot": "bumptex",
                        "width": 512,
                        "height": 512,
                    },
                    {
                        "category": "base",
                        "file": "base/4444444444444444.png",
                        "hash": "4444444444444444",
                        "material": "shader_0_d5ed50f4",
                        "part": "mask_test",
                        "slot": "muv_pbr_spec",
                        "width": 512,
                        "height": 512,
                    },
                    {
                        "category": "base",
                        "file": "base/5d7a3a87cc19967d.png",
                        "hash": "5d7a3a87cc19967d",
                        "material": "shader_0_d5ed50f4",
                        "part": "mask_test",
                        "slot": "speculartex2",
                        "width": 4,
                        "height": 4,
                    },
                ],
            }
            mf_path = root / "raw_textures" / "manifest.json"
            mf_path.write_text(json.dumps(manifest), encoding="utf-8")
            mf_idx = brm.load_manifest(mf_path)

            # Part 1: Direct manifest resolution prefers .png over .dds, binds Asset.Material, skips placeholder stub.
            res = brm.resolve_material_textures(
                "mask_test/shader00_d5ed50f4",
                {"shader_name": "ped_standard_muv", "shader_name_hash": "d5ed50f4"},
                None,
                mf_idx,
                root,
            )
            self.assertEqual(res["diffusetex"].name, "1111111111111111.png")
            self.assertEqual(res["speculartex"].name, "2222222222222222.png")
            self.assertEqual(res["bumptex"].name, "3333333333333333.png")
            self.assertEqual(res["muv_pbr_spec"].name, "4444444444444444.png")
            self.assertNotIn("speculartex2", res)

            # Part 2: GLB JSON chunk + `*_muv_mr.png` URI discovery finds raw `6666666666666666.png` automatically.
            glb_path = root / "sample.glb"
            _write_fake_glb(
                glb_path,
                {
                    "asset": {"version": "2.0"},
                    "images": [{"uri": "textures/ttpf/6666666666666666_muv_mr.png"}],
                    "textures": [{"source": 0}],
                    "materials": [
                        {
                            "name": "mask_uri_test/shader00_d5ed50f4",
                            "pbrMetallicRoughness": {"metallicRoughnessTexture": {"index": 0}},
                            "extras": {
                                "shader_name": "ped_standard_muv",
                                "shader_name_hash": "d5ed50f4",
                                "textures": [
                                    {
                                        "param_name": "bumptex",
                                        "param_hash": "1e77bf4c",
                                        "hash64": "5555555555555555",
                                        "png": "raw_textures/base/5555555555555555.png",
                                        "width": 512,
                                        "height": 512,
                                    }
                                ],
                            },
                        }
                    ],
                },
            )
            doc = brm.read_glb_json(glb_path)
            table = brm.extract_glb_material_table(doc)
            rec = table["mask_uri_test/shader00_d5ed50f4"]
            res2 = brm.resolve_material_textures(
                "mask_uri_test/shader00_d5ed50f4",
                rec["extras"],
                rec["gltf_mat"],
                mf_idx,
                root,
            )
            self.assertEqual(res2["muv_pbr_spec"].name, "6666666666666666.png")
            self.assertEqual(res2["bumptex"].name, "5555555555555555.png")

    def test_cutout_and_alpha_detection(self):
        self.assertTrue(brm.extract_muv_is_cutout_or_alpha("ped_standard_muv_cutout", "c78a3e26", None))
        self.assertTrue(brm.extract_muv_is_cutout_or_alpha("ped_standard_muv_alpha", "1c43a65b", None))
        self.assertTrue(brm.extract_muv_is_cutout_or_alpha("standard", "00000000", {"alphaMode": "MASK"}))
        self.assertFalse(brm.extract_muv_is_cutout_or_alpha("ped_standard_muv", "d5ed50f4", {"alphaMode": "OPAQUE"}))

    def test_armature_of_object_resolves_armature_parent_and_modifier(self):
        class FakeMod:
            def __init__(self, mtype, obj):
                self.type = mtype
                self.object = obj

        class FakeObj:
            def __init__(self, otype, parent=None, modifiers=()):
                self.type = otype
                self.parent = parent
                self.modifiers = modifiers

        arm = FakeObj("ARMATURE")
        child = FakeObj("MESH", parent=arm)
        mod_mesh = FakeObj("MESH", modifiers=(FakeMod("ARMATURE", arm),))
        loose = FakeObj("MESH")

        self.assertIs(brm._armature_of_object(arm), arm)
        self.assertIs(brm._armature_of_object(child), arm)
        self.assertIs(brm._armature_of_object(mod_mesh), arm)
        self.assertIsNone(brm._armature_of_object(loose))
        self.assertIsNone(brm._armature_of_object(None))

    def test_muv_secmo_hash_and_material_recipe_resolution(self):
        # Verified joaat("ped_standard_muv_secmo") == "39ddb9ca"
        self.assertIn("39ddb9ca", brm.MUV_SHADER_HASHES)
        self.assertNotIn("dd5f5fb4", brm.MUV_SHADER_HASHES)
        self.assertEqual(brm.classify_shader_family(None, "39ddb9ca"), ("muv", False))
        self.assertEqual(brm.classify_shader_family("ped_standard_muv_secmo", "39ddb9ca"), ("muv", False))

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            raw_dir = root / "raw_textures"
            raw_dir.mkdir(parents=True)
            manifest = {
                "version": 1,
                "files": 1,
                "entries": [],
                "materials": [
                    {
                        "part": "sample_jacket",
                        "material": "shader_0_39ddb9ca",
                        "shader": "ped_standard_muv_secmo",
                        "shader_hash": "39ddb9ca",
                        "fabric": {
                            "preset": "12345678",
                            "subs": [{"index": 0, "stops_a": [[0.1, 0.0, 0.0], [0.5, 0.1, 0.1], [0.9, 0.3, 0.3]]}],
                            "stitches": {"active": True, "blend": 1.0, "uv_channel": 2},
                        },
                    }
                ],
            }
            mf_path = raw_dir / "manifest.json"
            mf_path.write_text(json.dumps(manifest), encoding="utf-8")
            mf_idx = brm.load_manifest(mf_path)
            rec = brm.resolve_material_recipe("sample_jacket/shader00_39ddb9ca", {"shader_name_hash": "39ddb9ca"}, mf_idx)
            self.assertIsNotNone(rec)
            self.assertEqual(rec["fabric"]["preset"], "12345678")
            # Standalone GLB without part prefix still resolves by (shader_index, shader_hash)
            rec2 = brm.resolve_material_recipe("shader00_39ddb9ca", {}, mf_idx)
            self.assertIsNotNone(rec2)
            self.assertEqual(rec2["fabric"]["stitches"]["uv_channel"], 2)

    def test_gradient3_ink_decoder_and_uv_name_helpers(self):
        stops = [[0.0, 0.0, 0.0], [0.5, 0.25, 0.0], [1.0, 1.0, 0.5]]
        self.assertEqual(brm.evaluate_gradient3(stops, 0.0), (0.0, 0.0, 0.0))
        self.assertEqual(brm.evaluate_gradient3(stops, 0.5), (0.5, 0.25, 0.0))
        self.assertEqual(brm.evaluate_gradient3(stops, 1.0), (1.0, 1.0, 0.5))
        r, g, b, a = brm.hsv_ink_word_to_rgb("ffff0000")
        self.assertGreater(r, 0.99)
        self.assertGreater(g, 0.99)
        self.assertGreater(b, 0.99)
        self.assertAlmostEqual(a, 1.0, places=3)
        self.assertEqual(brm.uv_map_name_for_index(["UVMap", "UVMap.001", "UVMap.002"], 2), "UVMap.002")
        self.assertEqual(brm.uv_map_name_for_index([], 2), "UVMap.002")
        self.assertEqual(brm.normalize_slot_name("materialid"), "materialid")


if __name__ == "__main__":
    unittest.main()
