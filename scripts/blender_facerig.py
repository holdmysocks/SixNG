"""Generate a pure-Python procedural facial control board for a SixNG character GLB.

    blender --python scripts/blender_facerig.py -- [<model.glb>] [--save <file.blend>]

Original driver layout and Blender facial control concept contributed by
luukholly (GitHub issue #801); rewritten as a standalone pure-Python procedural
generator requiring no bundled `.blend` file or character-specific asset names.

What it builds:
- Procedurally creates a 41-bone 2D facial control board (`FaceRig`) positioned
  beside the character's head, parented to `FACERIG_ROOT` (`Copy Transforms` to
  `SKEL_Head`, falling back to `BM_Head` Location + Rotation so head scaling
  never distorts control travel).
- Procedurally generates wireframe slider tracks and custom handle shapes in a
  hidden `WGT_FaceRig` collection, with per-bone `Limit Location` /
  `Limit Rotation` constraints and unused-axis locks matching each driver's
  exact travel range.
- Creates `EyeTargetMaster`, `EyeTarget.L/R`, and `EyeTrack.L/R` aligned to the
  character's evaluated `FB_L_Eyeball` / `FB_R_Eyeball` joints (if present),
  constraining the eyeballs via `Copy Rotation` so both 3D eye-aim targets and
  2D `EyeDir.L/R` sliders drive eye look cleanly without rest-pose pop.
- Auto-detects the character's head mesh and optional teeth mesh from any SixNG
  armature by inspecting `face_*` shape keys, installs up to 340 facial drivers
  (99 direct control-bone drivers + 241 corrective combination drivers), and
  skips unavailable shape keys or dependencies gracefully with a summary report.

Also works as an installable Blender 4.3+ / 5.x add-on (Edit > Preferences >
Add-ons > Install from Disk -> select `blender_facerig.py`) or from Blender's
Scripting tab (`View3D > Sidebar (N) > GTA Face Rig`).

Options:
    <model.glb>       Optional path to a SixNG character GLB. If omitted when
                      run inside Blender, rigs the active/selected SixNG
                      armature already in the scene.
    --save <path>     Save the resulting scene as a `.blend` file.
    --rig-name <name> Custom object name for the generated facial rig
                      (default: `FaceRig`).
    --board-side <s > Side of the head to place the control board: `left`
                      (default, character's left / viewer's right) or `right`.
    --no-eyes         Skip eyeball `Copy Rotation` constraints even when
                      `FB_L_Eyeball` / `FB_R_Eyeball` exist.
"""

import math
import os
import sys

bl_info = {
    "name": "SixNG Procedural Face Rig",
    "author": "SixNG contributors (driver layout by luukholly, GH #801)",
    "version": (1, 0, 0),
    "blender": (4, 3, 0),
    "location": "View3D > Sidebar > GTA Face Rig",
    "description": "Procedurally create a facial control board and wire available SixNG facial shape-key drivers",
    "category": "Rigging",
}

# When run from Blender's Scripting tab: e.g. ["character.glb"] or [] for active armature.
ARGS: list[str] = []

ROOT_BONE = "FACERIG_ROOT"
BOARD_FRAME_BONE = "FaceBoard_Frame"
EYE_MASTER_BONE = "EyeTargetMaster"
EYE_TARGETS = (("FB_L_Eyeball", "EyeTrack.L", "EyeTarget.L", "EyeDir.L"), ("FB_R_Eyeball", "EyeTrack.R", "EyeTarget.R", "EyeDir.R"))
MAIN_HEAD_BONES = ("SKEL_Head", "BM_Head")
CONSTRAINT_PREFIX = "SIXNG_FaceRig_"
WIDGET_COLLECTION_PREFIX = "WGT_"

# Standard linear slider travel (metres): +-0.01 m * 100 = 0..1 shape-key value.
SLIDER_TRAVEL = 0.01
# Eyeball travel at full EyeDir slider (radians): the game turns the eyeballs
# 40 deg sideways and 30 deg up/down at full `face_l_eye` / `face_r_eye`.
EYE_YAW_MAX = math.radians(40.0)
EYE_PITCH_MAX = math.radians(30.0)
# Standard lip-funnel / lip-suck rotation travel (radians): +-1/3 rad * 3 = 0..1.
ROT_TRAVEL = 1.0 / 3.0

# 2D board layout in metres relative to board centre:
#   +X = character's left (viewer's right), +Z = up.
# Every control has generous spacing (>= 0.030 m) so 2 cm x 2 cm slider boxes
# never overlap.
BOARD_LAYOUT: dict[str, tuple[float, float]] = {
    # Row 1: Brows
    "BrowOuter.R": (-0.080, 0.115),
    "Brow.R": (-0.050, 0.115),
    "BrowInner.R": (-0.020, 0.115),
    "BrowInner.L": (0.020, 0.115),
    "Brow.L": (0.050, 0.115),
    "BrowOuter.L": (0.080, 0.115),
    # Row 2: Eyes & Lids
    "LidUpper.R": (-0.078, 0.075),
    "EyeDir.R": (-0.048, 0.075),
    "LidLower.R": (-0.018, 0.075),
    "LidLower.L": (0.018, 0.075),
    "EyeDir.L": (0.048, 0.075),
    "LidUpper.L": (0.078, 0.075),
    # Row 3: Cheeks & Nose
    "SuckPuff.R": (-0.085, 0.035),
    "Cheek.R": (-0.053, 0.035),
    "Nose.R": (-0.020, 0.035),
    "Nose.L": (0.020, 0.035),
    "Cheek.L": (0.053, 0.035),
    "SuckPuff.L": (0.085, 0.035),
    # Row 4: Upper Lip & Sneer
    "Sneer.R": (-0.085, -0.005),
    "LipPart.Upper.R": (-0.052, -0.005),
    "UpperLip.R": (-0.020, -0.005),
    "UpperLip.L": (0.020, -0.005),
    "LipPart.Upper.L": (0.052, -0.005),
    "Sneer.L": (0.085, -0.005),
    # Row 5: Mouth Corners, Dimples, Stretch/Pucker & Swish
    "Dimple.R": (-0.088, -0.045),
    "LipCorner.R": (-0.056, -0.045),
    "LipStretchPucker.R": (-0.026, -0.045),
    "Swish": (0.000, -0.045),
    "LipStretchPucker.L": (0.026, -0.045),
    "LipCorner.L": (0.056, -0.045),
    "Dimple.L": (0.088, -0.045),
    # Row 6: Lower Lip & Lip Press
    "LipPress.R": (-0.085, -0.085),
    "LipPart.Lower.R": (-0.052, -0.085),
    "LowerLip.R": (-0.020, -0.085),
    "LowerLip.L": (0.020, -0.085),
    "LipPart.Lower.L": (0.052, -0.085),
    "LipPress.L": (0.085, -0.085),
    # Row 7: Chin & Jaw
    "Chin.R": (-0.065, -0.125),
    "JawMid": (-0.022, -0.125),
    "Jaw": (0.022, -0.125),
    "Chin.L": (0.065, -0.125),
}

DIRECT_DRIVERS = (
    ('HEAD', 'face_039_jaw_open', 'Jaw', 'LOC_Y', -100.0),
    ('HEAD', 'face_037_jaw_forward', 'Jaw', 'LOC_X', 100.0),
    ('HEAD', 'face_038_jaw_left', 'Jaw', 'LOC_Z', -100.0),
    ('HEAD', 'face_040_jaw_right', 'Jaw', 'LOC_Z', 100.0),
    ('HEAD', 'face_000_l_innerbrow_raise', 'BrowInner.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_001_r_innerbrow_raise', 'BrowInner.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_004_l_outerbrow_raiser', 'BrowOuter.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_005_r_outerbrow_raiser', 'BrowOuter.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_002_l_innerbrow_lower', 'Brow.L', 'LOC_Y', -100.0),
    ('HEAD', 'face_003_r_innerbrow_lower', 'Brow.R', 'LOC_Y', -100.0),
    ('HEAD', 'face_006_l_brow_in', 'Brow.L', 'LOC_Z', 100.0),
    ('HEAD', 'face_007_r_brow_in', 'Brow.R', 'LOC_Z', 100.0),
    ('HEAD', 'face_079_l_lipcorner_puller', 'LipCorner.L', 'LOC_Z', -100.0),
    ('HEAD', 'face_080_r_lipcorner_puller', 'LipCorner.R', 'LOC_Z', -100.0),
    ('HEAD', 'face_041_l_lipcorner_depressor', 'LipCorner.L', 'LOC_Y', -100.0),
    ('HEAD', 'face_042_r_lipcorner_depressor', 'LipCorner.R', 'LOC_Y', -100.0),
    ('HEAD', 'face_073_l_lipcorner_dimpler', 'Dimple.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_074_r_lipcorner_dimpler', 'Dimple.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_055_l_lipcorner_stretcher', 'LipStretchPucker.L', 'LOC_Z', -100.0),
    ('HEAD', 'face_056_r_lipcorner_stretcher', 'LipStretchPucker.R', 'LOC_Z', -100.0),
    ('HEAD', 'face_081_mouth_left', 'Swish', 'LOC_Z', -100.0),
    ('HEAD', 'face_082_mouth_right', 'Swish', 'LOC_Z', 100.0),
    ('HEAD', 'face_083_mouth_up', 'Swish', 'LOC_Y', 100.0),
    ('HEAD', 'face_043_l_lowerlip_funnel', 'LowerLip.L', 'ROT_Z', 3.0),
    ('HEAD', 'face_044_r_lowerlip_funnel', 'LowerLip.R', 'ROT_Z', -3.0),
    ('HEAD', 'face_045_l_upperlip_funnel', 'UpperLip.L', 'ROT_Z', 3.0),
    ('HEAD', 'face_046_r_upperlip_funnel', 'UpperLip.R', 'ROT_Z', -3.0),
    ('HEAD', 'face_077_l_lowerlip_depressor', 'LowerLip.L', 'LOC_Y', -100.0),
    ('HEAD', 'face_078_r_lowerlip_depressor', 'LowerLip.R', 'LOC_Y', -100.0),
    ('HEAD', 'face_017_l_upperlip_raiser', 'UpperLip.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_016_r_upperlip_raiser', 'UpperLip.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_051_l_lowerlip_pucker', 'LipStretchPucker.L', 'LOC_Z', 100.0),
    ('HEAD', 'face_052_r_lowerlip_pucker', 'LipStretchPucker.R', 'LOC_Z', 100.0),
    ('HEAD', 'face_014_l_lowerlipchin_raiser', 'Chin.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_015_r_lowerlipchin_raiser', 'Chin.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_095_l_upperlip_raiser', 'Sneer.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_096_r_upperlip_raiser', 'Sneer.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_010_l_cheek_raiser', 'Cheek.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_011_r_cheek_raiser', 'Cheek.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_013_l_cheek_suck', 'SuckPuff.L', 'LOC_Z', 100.0),
    ('HEAD', 'face_012_r_cheek_suck', 'SuckPuff.R', 'LOC_Z', 100.0),
    ('HEAD', 'face_008_l_cheek_puff', 'SuckPuff.L', 'LOC_Z', -100.0),
    ('HEAD', 'face_009_r_cheek_puff', 'SuckPuff.R', 'LOC_Z', -100.0),
    ('HEAD', 'face_022_l_eye_look_down', 'EyeDir.L', 'LOC_Y', -100.0),
    ('HEAD', 'face_023_r_eye_look_down', 'EyeDir.R', 'LOC_Y', -100.0),
    ('HEAD', 'face_028_l_eye_look_up', 'EyeDir.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_029_r_eye_look_up', 'EyeDir.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_026_l_eye_look_in', 'EyeDir.L', 'LOC_Z', 100.0),
    ('HEAD', 'face_024_l_eye_look_out', 'EyeDir.L', 'LOC_Z', -100.0),
    ('HEAD', 'face_027_r_eye_look_out', 'EyeDir.R', 'LOC_Z', -100.0),
    ('HEAD', 'face_025_r_eye_look_in', 'EyeDir.R', 'LOC_Z', 100.0),
    ('HEAD', 'face_020_l_eyelid_close', 'LidUpper.L', 'LOC_Y', -100.0),
    ('HEAD', 'face_021_r_eyelid_close', 'LidUpper.R', 'LOC_Y', -100.0),
    ('HEAD', 'face_030_l_eye_squint', 'LidLower.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_031_r_eye_squint', 'LidLower.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_032_l_eyelid_wide', 'LidUpper.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_033_r_eyelid_wide', 'LidUpper.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_018_l_nose_wrinkler', 'Nose.L', 'LOC_Y', -100.0),
    ('HEAD', 'face_019_r_nose_wrinkler', 'Nose.R', 'LOC_Y', -100.0),
    ('HEAD', 'face_089_r_nose_wrinkler', 'Nose.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_088_l_nose_wrinkler', 'Nose.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_093_r_nose_dilate', 'Nose.R', 'LOC_Z', -100.0),
    ('HEAD', 'face_092_l_nose_dilate', 'Nose.L', 'LOC_Z', -100.0),
    ('HEAD', 'face_091_r_nose_compress', 'Nose.R', 'LOC_Z', 100.0),
    ('HEAD', 'face_090_l_nose_compress', 'Nose.L', 'LOC_Z', 100.0),
    ('HEAD', 'face_035_jaw_close', 'Jaw', 'LOC_Y', 100.0),
    ('HEAD', 'face_034_jaw_back', 'Jaw', 'LOC_X', -100.0),
    ('HEAD', 'face_076_r_lipcorner_sharppuller', 'LipCorner.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_075_l_lipcorner_sharppuller', 'LipCorner.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_054_r_upperlip_pucker', 'LipStretchPucker.R', 'LOC_Z', 100.0),
    ('HEAD', 'face_053_l_upperlip_pucker', 'LipStretchPucker.L', 'LOC_Z', 100.0),
    ('HEAD', 'face_058_r_lowerlip_suck', 'LowerLip.R', 'ROT_Z', 3.0),
    ('HEAD', 'face_057_l_lowerlip_suck', 'LowerLip.L', 'ROT_Z', -3.0),
    ('HEAD', 'face_060_r_upperlip_suck', 'UpperLip.R', 'ROT_Z', 3.0),
    ('HEAD', 'face_059_l_upperlip_suck', 'UpperLip.L', 'ROT_Z', -3.0),
    ('HEAD', 'face_047_l_lowerlip_press', 'LipPress.L', 'LOC_Z', 100.0),
    ('HEAD', 'face_049_l_upperlip_press', 'LipPress.L', 'LOC_Z', 100.0),
    ('HEAD', 'face_048_r_lowerlip_press', 'LipPress.R', 'LOC_Z', 100.0),
    ('HEAD', 'face_050_r_upperlip_press', 'LipPress.R', 'LOC_Z', 100.0),
    ('HEAD', 'face_062_r_lowerlip_tightener', 'LowerLip.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_061_l_lowerlip_tightener', 'LowerLip.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_064_r_upperlip_tightener', 'UpperLip.R', 'LOC_Y', -100.0),
    ('HEAD', 'face_063_l_upperlip_tightener', 'UpperLip.L', 'LOC_Y', -100.0),
    ('HEAD', 'face_423_mouth_down', 'Swish', 'LOC_Y', -100.0),
    ('HEAD', 'face_065_l_upperlip_part', 'LipPart.Upper.L', 'LOC_Y', 100.0),
    ('HEAD', 'face_066_r_upperlip_part', 'LipPart.Upper.R', 'LOC_Y', 100.0),
    ('HEAD', 'face_067_l_lowerlip_part', 'LipPart.Lower.L', 'LOC_Y', -100.0),
    ('HEAD', 'face_068_r_lowerlip_part', 'LipPart.Lower.R', 'LOC_Y', -100.0),
    ('HEAD', 'face_069_r_upperlip_blow', 'Swish', 'LOC_X', 100.0),
    ('HEAD', 'face_070_l_upperlip_blow', 'Swish', 'LOC_X', 100.0),
    ('HEAD', 'face_071_l_lowerlip_blow', 'Swish', 'LOC_X', 100.0),
    ('HEAD', 'face_072_r_lowerlip_blow', 'Swish', 'LOC_X', 100.0),
    ('HEAD', 'face_036_jaw_open_mid', 'JawMid', 'LOC_Y', -100.0),
    ('TEETH', 'face_039_jaw_open', 'Jaw', 'LOC_Y', -100.0),
    ('TEETH', 'face_037_jaw_forward', 'Jaw', 'LOC_X', 100.0),
    ('TEETH', 'face_038_jaw_left', 'Jaw', 'LOC_Z', -100.0),
    ('TEETH', 'face_040_jaw_right', 'Jaw', 'LOC_Z', 100.0),
    ('TEETH', 'face_034_jaw_back', 'Jaw', 'LOC_X', -100.0),
    ('TEETH', 'face_036_jaw_open_mid', 'JawMid', 'LOC_Y', -100.0),
)

CORRECTIVE_DRIVERS = (
    ('HEAD', 'face_140_l_lowerlipchin_raiser_x_l_upperlipchin_raiser_plus9', ('face_014_l_lowerlipchin_raiser', 'face_017_l_upperlip_raiser')),
    ('HEAD', 'face_141_r_lowerlipchin_raiser_x_r_upperlipchin_raiser_plus9', ('face_015_r_lowerlipchin_raiser', 'face_016_r_upperlip_raiser')),
    ('HEAD', 'face_149_l_innerbrow_raise_x_outerbrow_raiser', ('face_000_l_innerbrow_raise', 'face_004_l_outerbrow_raiser')),
    ('HEAD', 'face_150_r_outerbrow_raiser_x_innerbrow_raise', ('face_005_r_outerbrow_raiser', 'face_001_r_innerbrow_raise')),
    ('HEAD', 'face_151_l_nose_wrinkler_x_innerbrow_lower', ('face_018_l_nose_wrinkler', 'face_002_l_innerbrow_lower')),
    ('HEAD', 'face_152_r_innerbrow_lower_x_nose_wrinkler', ('face_003_r_innerbrow_lower', 'face_019_r_nose_wrinkler')),
    ('HEAD', 'face_153_l_innerbrow_raise_x_outerbrow_raiser_x_brow_in', ('face_000_l_innerbrow_raise', 'face_004_l_outerbrow_raiser', 'face_006_l_brow_in')),
    ('HEAD', 'face_154_r_outerbrow_raiser_x_innerbrow_raise_x_brow_in', ('face_005_r_outerbrow_raiser', 'face_001_r_innerbrow_raise', 'face_007_r_brow_in')),
    ('HEAD', 'face_155_l_innerbrow_raise_x_brow_in', ('face_000_l_innerbrow_raise', 'face_006_l_brow_in')),
    ('HEAD', 'face_156_r_innerbrow_raise_x_brow_in', ('face_001_r_innerbrow_raise', 'face_007_r_brow_in')),
    ('HEAD', 'face_157_l_innerbrow_raise_x_brow_in', ('face_000_l_innerbrow_raise', 'face_006_l_brow_in')),
    ('HEAD', 'face_158_r_innerbrow_raise_x_brow_in', ('face_001_r_innerbrow_raise', 'face_007_r_brow_in')),
    ('HEAD', 'face_159_l_eyelid_close_x_innerbrow_lower_x_brow_in', ('face_020_l_eyelid_close', 'face_002_l_innerbrow_lower', 'face_006_l_brow_in')),
    ('HEAD', 'face_160_r_innerbrow_lower_x_eyelid_close_x_brow_in', ('face_003_r_innerbrow_lower', 'face_021_r_eyelid_close', 'face_007_r_brow_in')),
    ('HEAD', 'face_161_l_innerbrow_lower_x_outerbrow_raiser_x_brow_in', ('face_002_l_innerbrow_lower', 'face_004_l_outerbrow_raiser', 'face_006_l_brow_in')),
    ('HEAD', 'face_162_r_outerbrow_raiser_x_innerbrow_lower_x_brow_in', ('face_005_r_outerbrow_raiser', 'face_003_r_innerbrow_lower', 'face_007_r_brow_in')),
    ('HEAD', 'face_163_l_innerbrow_lower_x_brow_in', ('face_002_l_innerbrow_lower', 'face_006_l_brow_in')),
    ('HEAD', 'face_164_r_innerbrow_lower_x_brow_in', ('face_003_r_innerbrow_lower', 'face_007_r_brow_in')),
    ('HEAD', 'face_165_l_outerbrow_raiser_x_brow_in', ('face_004_l_outerbrow_raiser', 'face_006_l_brow_in')),
    ('HEAD', 'face_166_r_outerbrow_raiser_x_brow_in', ('face_005_r_outerbrow_raiser', 'face_007_r_brow_in')),
    ('HEAD', 'face_167_l_cheek_raiser_x_eye_squint', ('face_010_l_cheek_raiser', 'face_030_l_eye_squint')),
    ('HEAD', 'face_168_r_eye_squint_x_cheek_raiser', ('face_031_r_eye_squint', 'face_011_r_cheek_raiser')),
    ('HEAD', 'face_169_l_nose_wrinkler_x_cheek_raiser', ('face_018_l_nose_wrinkler', 'face_010_l_cheek_raiser')),
    ('HEAD', 'face_170_r_nose_wrinkler_x_cheek_raiser', ('face_019_r_nose_wrinkler', 'face_011_r_cheek_raiser')),
    ('HEAD', 'face_172_r_lipcorner_puller_x_cheek_raiser', ('face_080_r_lipcorner_puller', 'face_011_r_cheek_raiser')),
    ('HEAD', 'face_173_l_lowerlipchin_raiser_x_l_upperlipchin_raiser_plus2', ('face_014_l_lowerlipchin_raiser', 'face_017_l_upperlip_raiser')),
    ('HEAD', 'face_174_r_lowerlipchin_raiser_x_r_upperlipchin_raiser_plus2', ('face_015_r_lowerlipchin_raiser', 'face_016_r_upperlip_raiser')),
    ('HEAD', 'face_175_l_lowerlipchin_raiser_x_l_upperlipchin_raiser_plus2', ('face_014_l_lowerlipchin_raiser', 'face_017_l_upperlip_raiser')),
    ('HEAD', 'face_176_r_lowerlipchin_raiser_x_r_upperlipchin_raiser_plus2', ('face_015_r_lowerlipchin_raiser', 'face_016_r_upperlip_raiser')),
    ('HEAD', 'face_179_l_lowerlipchin_raiser_x_lipcorner_depressor', ('face_014_l_lowerlipchin_raiser', 'face_041_l_lipcorner_depressor')),
    ('HEAD', 'face_180_r_lowerlipchin_raiser_x_lipcorner_depressor', ('face_015_r_lowerlipchin_raiser', 'face_042_r_lipcorner_depressor')),
    ('HEAD', 'face_181_l_llipchin_raiser_x_ulipchin_raiser_x_corner_stretch', ('face_014_l_lowerlipchin_raiser', 'face_017_l_upperlip_raiser', 'face_055_l_lipcorner_stretcher')),
    ('HEAD', 'face_182_r_llipchin_raiser_x_ulipchin_raiser_x_corner_stretch', ('face_015_r_lowerlipchin_raiser', 'face_016_r_upperlip_raiser', 'face_056_r_lipcorner_stretcher')),
    ('HEAD', 'face_183_r_upperlipchin_raiser_x_upperlip_tightener', ('face_016_r_upperlip_raiser', 'face_064_r_upperlip_tightener')),
    ('HEAD', 'face_184_l_upperlipchin_raiser_x_upperlip_tightener', ('face_017_l_upperlip_raiser', 'face_063_l_upperlip_tightener')),
    ('HEAD', 'face_185_r_lowerlipchin_raiser_x_lowerlip_tightener', ('face_015_r_lowerlipchin_raiser', 'face_062_r_lowerlip_tightener')),
    ('HEAD', 'face_186_l_lowerlipchin_raiser_x_lowerlip_tightener', ('face_014_l_lowerlipchin_raiser', 'face_061_l_lowerlip_tightener')),
    ('HEAD', 'face_187_r_lowerlipchin_raiser_x_upperlipchin_raiser_plus3', ('face_015_r_lowerlipchin_raiser', 'face_016_r_upperlip_raiser')),
    ('HEAD', 'face_188_l_lowerlipchin_raiser_x_upperlipchin_raiser_plus3', ('face_014_l_lowerlipchin_raiser', 'face_017_l_upperlip_raiser')),
    ('HEAD', 'face_191_l_eyelid_close_x_eye_look_down', ('face_020_l_eyelid_close', 'face_022_l_eye_look_down')),
    ('HEAD', 'face_192_r_eyelid_close_x_eye_look_down', ('face_021_r_eyelid_close', 'face_023_r_eye_look_down')),
    ('HEAD', 'face_193_l_eyelid_close_x_eye_look_out', ('face_020_l_eyelid_close', 'face_024_l_eye_look_out')),
    ('HEAD', 'face_194_r_eyelid_close_x_eye_look_in', ('face_021_r_eyelid_close', 'face_025_r_eye_look_in')),
    ('HEAD', 'face_195_l_eyelid_close_x_eye_look_in', ('face_020_l_eyelid_close', 'face_026_l_eye_look_in')),
    ('HEAD', 'face_196_r_eyelid_close_x_eye_look_out', ('face_021_r_eyelid_close', 'face_027_r_eye_look_out')),
    ('HEAD', 'face_197_l_eyelid_close_x_eye_look_up', ('face_020_l_eyelid_close', 'face_028_l_eye_look_up')),
    ('HEAD', 'face_198_r_eyelid_close_x_eye_look_up', ('face_021_r_eyelid_close', 'face_029_r_eye_look_up')),
    ('HEAD', 'face_199_l_eye_look_out_x_eye_look_down', ('face_024_l_eye_look_out', 'face_022_l_eye_look_down')),
    ('HEAD', 'face_200_r_eye_look_in_x_eye_look_down', ('face_025_r_eye_look_in', 'face_023_r_eye_look_down')),
    ('HEAD', 'face_201_l_eyelid_wide_x_eye_look_down', ('face_032_l_eyelid_wide', 'face_022_l_eye_look_down')),
    ('HEAD', 'face_202_r_eyelid_wide_x_eye_look_down', ('face_033_r_eyelid_wide', 'face_023_r_eye_look_down')),
    ('HEAD', 'face_203_l_eye_look_in_x_eye_look_down', ('face_026_l_eye_look_in', 'face_022_l_eye_look_down')),
    ('HEAD', 'face_204_r_eye_look_out_x_eye_look_down', ('face_027_r_eye_look_out', 'face_023_r_eye_look_down')),
    ('HEAD', 'face_217_l_eye_look_out_x_eye_look_up', ('face_024_l_eye_look_out', 'face_028_l_eye_look_up')),
    ('HEAD', 'face_218_r_eye_look_in_x_eye_look_up', ('face_025_r_eye_look_in', 'face_029_r_eye_look_up')),
    ('HEAD', 'face_219_l_eye_look_in_x_eye_look_up', ('face_026_l_eye_look_in', 'face_028_l_eye_look_up')),
    ('HEAD', 'face_220_r_eye_look_out_x_eye_look_up', ('face_027_r_eye_look_out', 'face_029_r_eye_look_up')),
    ('HEAD', 'face_221_l_eye_squint_x_eye_look_up', ('face_030_l_eye_squint', 'face_028_l_eye_look_up')),
    ('HEAD', 'face_222_r_eye_look_up_x_eye_squint', ('face_029_r_eye_look_up', 'face_031_r_eye_squint')),
    ('HEAD', 'face_223_l_eye_squint_x_eye_look_down', ('face_030_l_eye_squint', 'face_022_l_eye_look_down')),
    ('HEAD', 'face_224_r_eye_look_down_x_eye_squint', ('face_023_r_eye_look_down', 'face_031_r_eye_squint')),
    ('HEAD', 'face_225_l_eyelid_close_x_eye_squint', ('face_020_l_eyelid_close', 'face_030_l_eye_squint')),
    ('HEAD', 'face_226_r_eyelid_close_x_eye_squint', ('face_021_r_eyelid_close', 'face_031_r_eye_squint')),
    ('HEAD', 'face_228_jaw_open_x_l_cheek_suck', ('face_039_jaw_open', 'face_013_l_cheek_suck')),
    ('HEAD', 'face_229_jaw_open_x_r_cheek_suck', ('face_039_jaw_open', 'face_012_r_cheek_suck')),
    ('HEAD', 'face_230_jaw_open_x_l_cheek_suck_x_l_upperlip_together', ('face_039_jaw_open', 'face_013_l_cheek_suck', 'face_049_l_upperlip_press')),
    ('HEAD', 'face_231_jaw_open_x_r_cheek_suck_x_r_upperlip_together', ('face_039_jaw_open', 'face_012_r_cheek_suck', 'face_050_r_upperlip_press')),
    ('HEAD', 'face_232_jaw_open_x_l_cheek_suck_x_l_lowerlip_together', ('face_039_jaw_open', 'face_013_l_cheek_suck', 'face_047_l_lowerlip_press')),
    ('HEAD', 'face_233_jaw_open_x_r_cheek_suck_x_r_lowerlip_together', ('face_039_jaw_open', 'face_012_r_cheek_suck', 'face_048_r_lowerlip_press')),
    ('HEAD', 'face_234_jaw_open_x_l_lipcorner_depressor', ('face_039_jaw_open', 'face_041_l_lipcorner_depressor')),
    ('HEAD', 'face_235_jaw_open_x_r_lipcorner_depressor', ('face_039_jaw_open', 'face_042_r_lipcorner_depressor')),
    ('HEAD', 'face_236_jaw_open_x_l_lipcorner_puller', ('face_039_jaw_open', 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_237_jaw_open_x_r_lipcorner_puller', ('face_039_jaw_open', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_238_l_lipcorner_dimpler_x_jaw_open_x_l_lipcorner_puller', ('face_073_l_lipcorner_dimpler', 'face_039_jaw_open', 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_239_r_lipcorner_dimpler_x_jaw_open_x_r_lipcorner_puller', ('face_074_r_lipcorner_dimpler', 'face_039_jaw_open', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_240_l_lowerlip_depressor_x_jaw_open_x_l_lipcorner_puller', ('face_077_l_lowerlip_depressor', 'face_039_jaw_open', 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_241_r_lowerlip_depressor_x_jaw_open_x_r_lipcorner_puller', ('face_078_r_lowerlip_depressor', 'face_039_jaw_open', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_242_jaw_open_x_r_lipcorner_puller_x_r_upperlip_raiser', ('face_039_jaw_open', 'face_080_r_lipcorner_puller', 'face_016_r_upperlip_raiser')),
    ('HEAD', 'face_243_jaw_open_x_l_lipcorner_puller_x_l_upperlip_raiser', ('face_039_jaw_open', 'face_079_l_lipcorner_puller', 'face_017_l_upperlip_raiser')),
    ('HEAD', 'face_244_jaw_open_x_l_lowerlip_funnel', ('face_039_jaw_open', 'face_043_l_lowerlip_funnel')),
    ('HEAD', 'face_245_jaw_open_x_r_lowerlip_funnel', ('face_039_jaw_open', 'face_044_r_lowerlip_funnel')),
    ('HEAD', 'face_246_jaw_open_x_l_upperlip_funnel', ('face_039_jaw_open', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_247_jaw_open_x_r_upperlip_funnel', ('face_039_jaw_open', 'face_046_r_upperlip_funnel')),
    ('HEAD', 'face_248_jaw_open_x_l_lowerlip_pucker', ('face_039_jaw_open', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_249_jaw_open_x_r_lowerlip_pucker', ('face_039_jaw_open', 'face_052_r_lowerlip_pucker')),
    ('HEAD', 'face_250_jaw_open_x_l_upperlip_pucker', ('face_039_jaw_open', 'face_053_l_upperlip_pucker')),
    ('HEAD', 'face_251_jaw_open_x_r_upperlip_pucker', ('face_039_jaw_open', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_252_jaw_open_x_l_lowerlip_funnel_x_l_lowerlip_pucker', ('face_039_jaw_open', 'face_043_l_lowerlip_funnel', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_253_jaw_open_x_r_lowerlip_pucker_x_r_lowerlip_funnel', ('face_039_jaw_open', 'face_052_r_lowerlip_pucker', 'face_044_r_lowerlip_funnel')),
    ('HEAD', 'face_254_jaw_open_x_l_upperlip_pucker_x_l_upperlip_funnel', ('face_039_jaw_open', 'face_053_l_upperlip_pucker', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_255_jaw_open_x_r_upperlip_funnel_x_r_upperlip_pucker', ('face_039_jaw_open', 'face_046_r_upperlip_funnel', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_256_jaw_open_x_l_upperlip_pucker_x_l_upperlip_funnel', ('face_039_jaw_open', 'face_053_l_upperlip_pucker', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_257_jaw_open_x_r_upperlip_funnel_x_r_upperlip_pucker', ('face_039_jaw_open', 'face_046_r_upperlip_funnel', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_258_jaw_open_x_l_lowerlip_funnel_x_l_lowerlip_pucker', ('face_039_jaw_open', 'face_043_l_lowerlip_funnel', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_259_jaw_open_x_r_lowerlip_pucker_x_r_lowerlip_funnel', ('face_039_jaw_open', 'face_052_r_lowerlip_pucker', 'face_044_r_lowerlip_funnel')),
    ('HEAD', 'face_260_jaw_open_x_r_upperlip_suck', ('face_039_jaw_open', 'face_060_r_upperlip_suck')),
    ('HEAD', 'face_261_jaw_open_x_l_upperlip_suck', ('face_039_jaw_open', 'face_059_l_upperlip_suck')),
    ('HEAD', 'face_262_jaw_open_x_r_lowerlip_suck', ('face_039_jaw_open', 'face_058_r_lowerlip_suck')),
    ('HEAD', 'face_263_jaw_open_x_l_lowerlip_suck', ('face_039_jaw_open', 'face_057_l_lowerlip_suck')),
    ('HEAD', 'face_264_jaw_open_x_r_upperlip_suck', ('face_039_jaw_open', 'face_060_r_upperlip_suck')),
    ('HEAD', 'face_268_jaw_open_x_l_upperlip_tightener', ('face_039_jaw_open', 'face_063_l_upperlip_tightener')),
    ('HEAD', 'face_269_jaw_open_x_r_upperlip_tightener', ('face_039_jaw_open', 'face_064_r_upperlip_tightener')),
    ('HEAD', 'face_270_jaw_open_x_l_lowerlip_tightener', ('face_039_jaw_open', 'face_061_l_lowerlip_tightener')),
    ('HEAD', 'face_271_jaw_open_x_r_lowerlip_tightener', ('face_039_jaw_open', 'face_062_r_lowerlip_tightener')),
    ('HEAD', 'face_272_l_neck_stretcher_x_jaw_open', ('face_086_l_neck_stretcher_or_lipcorner_stretcher', 'face_039_jaw_open')),
    ('HEAD', 'face_273_r_neck_stretcher_x_jaw_open', ('face_087_r_neck_stretcher_or_lipcorner_stretcher', 'face_039_jaw_open')),
    ('HEAD', 'face_274_jaw_open_x_l_upperlip_tightener', ('face_039_jaw_open', 'face_063_l_upperlip_tightener')),
    ('HEAD', 'face_275_jaw_open_x_r_upperlip_tightener', ('face_039_jaw_open', 'face_064_r_upperlip_tightener')),
    ('HEAD', 'face_276_jaw_open_x_l_lowerlip_tightener', ('face_039_jaw_open', 'face_061_l_lowerlip_tightener')),
    ('HEAD', 'face_277_jaw_open_x_r_lowerlip_tightener', ('face_039_jaw_open', 'face_062_r_lowerlip_tightener')),
    ('HEAD', 'face_278_jaw_open_close_x_l_upperlip_suck', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_059_l_upperlip_suck')),
    ('HEAD', 'face_279_jaw_open_close_x_r_upperlip_suck', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_060_r_upperlip_suck')),
    ('HEAD', 'face_280_jaw_open_close_x_l_lowerlip_suck', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_057_l_lowerlip_suck')),
    ('HEAD', 'face_281_jaw_open_close_x_r_lowerlip_suck', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_058_r_lowerlip_suck')),
    ('HEAD', 'face_282_jaw_open_x_l_lowerlip_together', ('face_039_jaw_open', 'face_047_l_lowerlip_press')),
    ('HEAD', 'face_283_jaw_open_x_r_lowerlip_together', ('face_039_jaw_open', 'face_048_r_lowerlip_press')),
    ('HEAD', 'face_284_jaw_open_x_l_upperlip_together', ('face_039_jaw_open', 'face_049_l_upperlip_press')),
    ('HEAD', 'face_285_jaw_open_x_r_upperlip_together', ('face_039_jaw_open', 'face_050_r_upperlip_press')),
    ('HEAD', 'face_286_r_lowerlip_depressor_x_jaw_open', ('face_078_r_lowerlip_depressor', 'face_039_jaw_open')),
    ('HEAD', 'face_287_l_lowerlip_depressor_x_jaw_open', ('face_077_l_lowerlip_depressor', 'face_039_jaw_open')),
    ('HEAD', 'face_288_jaw_open_x_l_lipcorner_puller_x_l_lipcorner_stretcher', ('face_039_jaw_open', 'face_079_l_lipcorner_puller', 'face_055_l_lipcorner_stretcher')),
    ('HEAD', 'face_289_jaw_open_x_r_lipcorner_stretcher_x_r_lipcorner_puller', ('face_039_jaw_open', 'face_056_r_lipcorner_stretcher', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_290_jaw_open_x_l_lipcorner_puller_x_l_lipcorner_depressor', ('face_039_jaw_open', 'face_079_l_lipcorner_puller', 'face_041_l_lipcorner_depressor')),
    ('HEAD', 'face_291_jaw_open_x_r_lipcorner_depressor_x_r_lipcorner_puller', ('face_039_jaw_open', 'face_042_r_lipcorner_depressor', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_292_jaw_open_close_x_l_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_293_jaw_open_close_x_r_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_294_jaw_open_close_x_l_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_295_jaw_open_close_x_r_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_296_jaw_open_x_l_lipcorner_stretcher', ('face_039_jaw_open', 'face_055_l_lipcorner_stretcher')),
    ('HEAD', 'face_297_jaw_open_x_r_lipcorner_stretcher', ('face_039_jaw_open', 'face_056_r_lipcorner_stretcher')),
    ('HEAD', 'face_298_jaw_open_x_l_cheek_suck', ('face_039_jaw_open', 'face_013_l_cheek_suck')),
    ('HEAD', 'face_299_jaw_open_x_r_cheek_suck', ('face_039_jaw_open', 'face_012_r_cheek_suck')),
    ('HEAD', 'face_300_jaw_open_x_l_lipcorner_stretcher', ('face_039_jaw_open', 'face_055_l_lipcorner_stretcher')),
    ('HEAD', 'face_301_jaw_open_x_r_lipcorner_stretcher', ('face_039_jaw_open', 'face_056_r_lipcorner_stretcher')),
    ('HEAD', 'face_305_l_lowerlip_depressor_x_jaw_left', ('face_077_l_lowerlip_depressor', 'face_038_jaw_left')),
    ('HEAD', 'face_306_jaw_open_x_l_cheek_suck_x_l_upperlip_together', ('face_039_jaw_open', 'face_013_l_cheek_suck', 'face_049_l_upperlip_press')),
    ('HEAD', 'face_307_jaw_open_x_r_cheek_suck_x_r_upperlip_together', ('face_039_jaw_open', 'face_012_r_cheek_suck', 'face_050_r_upperlip_press')),
    ('HEAD', 'face_308_jaw_open_x_l_cheek_suck_x_l_lowerlip_together', ('face_039_jaw_open', 'face_013_l_cheek_suck', 'face_047_l_lowerlip_press')),
    ('HEAD', 'face_309_jaw_open_x_r_cheek_suck_x_r_lowerlip_together', ('face_039_jaw_open', 'face_012_r_cheek_suck', 'face_048_r_lowerlip_press')),
    ('HEAD', 'face_310_jaw_lr_x_jaw_open_close_plus3', ('face_038_jaw_left', ('face_039_jaw_open', 'face_035_jaw_close'))),
    ('HEAD', 'face_311_jaw_lr_x_jaw_open_close_plus3', ('face_040_jaw_right', ('face_039_jaw_open', 'face_035_jaw_close'))),
    ('HEAD', 'face_312_jaw_open_x_l_lowerlip_funnel', ('face_039_jaw_open', 'face_043_l_lowerlip_funnel')),
    ('HEAD', 'face_313_jaw_open_x_r_lowerlip_funnel', ('face_039_jaw_open', 'face_044_r_lowerlip_funnel')),
    ('HEAD', 'face_314_jaw_open_x_l_upperlip_funnel', ('face_039_jaw_open', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_315_jaw_open_x_r_upperlip_funnel', ('face_039_jaw_open', 'face_046_r_upperlip_funnel')),
    ('HEAD', 'face_316_jaw_open_x_l_lowerlip_funnel_x_l_lowerlip_pucker', ('face_039_jaw_open', 'face_043_l_lowerlip_funnel', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_317_jaw_open_x_r_lowerlip_pucker_x_r_lowerlip_funnel', ('face_039_jaw_open', 'face_052_r_lowerlip_pucker', 'face_044_r_lowerlip_funnel')),
    ('HEAD', 'face_318_jaw_open_x_l_upperlip_pucker_x_l_upperlip_funnel', ('face_039_jaw_open', 'face_053_l_upperlip_pucker', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_319_jaw_open_x_r_upperlip_funnel_x_r_upperlip_pucker', ('face_039_jaw_open', 'face_046_r_upperlip_funnel', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_320_jaw_open_x_l_lowerlip_pucker', ('face_039_jaw_open', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_321_jaw_open_x_r_lowerlip_pucker', ('face_039_jaw_open', 'face_052_r_lowerlip_pucker')),
    ('HEAD', 'face_322_jaw_open_x_l_upperlip_pucker', ('face_039_jaw_open', 'face_053_l_upperlip_pucker')),
    ('HEAD', 'face_323_jaw_open_x_r_upperlip_pucker', ('face_039_jaw_open', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_324_jaw_open_x_l_lowerlip_suck', ('face_039_jaw_open', 'face_057_l_lowerlip_suck')),
    ('HEAD', 'face_325_jaw_open_x_r_lowerlip_suck', ('face_039_jaw_open', 'face_058_r_lowerlip_suck')),
    ('HEAD', 'face_326_jaw_open_x_l_upperlip_suck', ('face_039_jaw_open', 'face_059_l_upperlip_suck')),
    ('HEAD', 'face_327_jaw_open_x_r_upperlip_suck', ('face_039_jaw_open', 'face_060_r_upperlip_suck')),
    ('HEAD', 'face_328_l_upperlip_pucker_x_upperlip_together', ('face_053_l_upperlip_pucker', 'face_049_l_upperlip_press')),
    ('HEAD', 'face_329_r_upperlip_pucker_x_upperlip_together', ('face_054_r_upperlip_pucker', 'face_050_r_upperlip_press')),
    ('HEAD', 'face_330_l_lowerlip_pucker_x_lowerlip_together', ('face_051_l_lowerlip_pucker', 'face_047_l_lowerlip_press')),
    ('HEAD', 'face_331_r_lowerlip_pucker_x_lowerlip_together', ('face_052_r_lowerlip_pucker', 'face_048_r_lowerlip_press')),
    ('HEAD', 'face_332_jaw_open_x_mouth_up', ('face_039_jaw_open', 'face_083_mouth_up')),
    ('HEAD', 'face_333_jaw_open_x_l_upperlip_raiser', ('face_039_jaw_open', 'face_017_l_upperlip_raiser')),
    ('HEAD', 'face_334_jaw_open_x_r_upperlip_raiser', ('face_039_jaw_open', 'face_016_r_upperlip_raiser')),
    ('HEAD', 'face_335_l_upperlip_raiser_x_upperlip_funnel', ('face_017_l_upperlip_raiser', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_336_r_upperlip_raiser_x_upperlip_funnel', ('face_016_r_upperlip_raiser', 'face_046_r_upperlip_funnel')),
    ('HEAD', 'face_337_l_lowerlip_depressor_x_jaw_open', ('face_077_l_lowerlip_depressor', 'face_039_jaw_open')),
    ('HEAD', 'face_338_r_lowerlip_depressor_x_jaw_open', ('face_078_r_lowerlip_depressor', 'face_039_jaw_open')),
    ('HEAD', 'face_342_r_lowerlip_depressor_x_jaw_right', ('face_078_r_lowerlip_depressor', 'face_040_jaw_right')),
    ('HEAD', 'face_343_l_lipcorner_puller_x_lipcorner_depressor', ('face_079_l_lipcorner_puller', 'face_041_l_lipcorner_depressor')),
    ('HEAD', 'face_344_r_lipcorner_depressor_x_lipcorner_puller', ('face_042_r_lipcorner_depressor', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_345_l_lipcorner_puller_x_lipcorner_sharppuller', ('face_079_l_lipcorner_puller', 'face_075_l_lipcorner_sharppuller')),
    ('HEAD', 'face_346_r_lipcorner_sharppuller_x_lipcorner_puller', ('face_076_r_lipcorner_sharppuller', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_347_l_lipcorner_dimpler_x_lipcorner_puller', ('face_073_l_lipcorner_dimpler', 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_348_r_lipcorner_dimpler_x_lipcorner_puller', ('face_074_r_lipcorner_dimpler', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_349_l_lipcorner_puller_x_upperlip_raiser', ('face_079_l_lipcorner_puller', 'face_017_l_upperlip_raiser')),
    ('HEAD', 'face_350_r_lipcorner_puller_x_upperlip_raiser', ('face_080_r_lipcorner_puller', 'face_016_r_upperlip_raiser')),
    ('HEAD', 'face_351_l_lowerlip_depressor_x_lipcorner_puller', ('face_077_l_lowerlip_depressor', 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_352_r_lowerlip_depressor_x_lipcorner_puller', ('face_078_r_lowerlip_depressor', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_353_l_lipcorner_puller_x_lowerlip_funnel', ('face_079_l_lipcorner_puller', 'face_043_l_lowerlip_funnel')),
    ('HEAD', 'face_354_r_lipcorner_puller_x_lowerlip_funnel', ('face_080_r_lipcorner_puller', 'face_044_r_lowerlip_funnel')),
    ('HEAD', 'face_355_l_lipcorner_puller_x_upperlip_funnel', ('face_079_l_lipcorner_puller', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_356_r_lipcorner_puller_x_upperlip_funnel', ('face_080_r_lipcorner_puller', 'face_046_r_upperlip_funnel')),
    ('HEAD', 'face_357_l_lipcorner_puller_x_lipcorner_stretcher', ('face_079_l_lipcorner_puller', 'face_055_l_lipcorner_stretcher')),
    ('HEAD', 'face_358_r_lipcorner_stretcher_x_lipcorner_puller', ('face_056_r_lipcorner_stretcher', 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_359_l_lipcorner_puller_x_nose_wrinkler', ('face_079_l_lipcorner_puller', 'face_018_l_nose_wrinkler')),
    ('HEAD', 'face_360_r_lipcorner_puller_x_nose_wrinkler', ('face_080_r_lipcorner_puller', 'face_019_r_nose_wrinkler')),
    ('HEAD', 'face_361_jaw_open_close_x_l_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_362_jaw_open_close_x_r_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_363_l_lipcorner_puller_x_lowerlip_pucker', ('face_079_l_lipcorner_puller', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_364_r_lipcorner_puller_x_lowerlip_pucker', ('face_080_r_lipcorner_puller', 'face_052_r_lowerlip_pucker')),
    ('HEAD', 'face_365_l_lipcorner_puller_x_upperlip_pucker', ('face_079_l_lipcorner_puller', 'face_053_l_upperlip_pucker')),
    ('HEAD', 'face_366_r_lipcorner_puller_x_upperlip_pucker', ('face_080_r_lipcorner_puller', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_367_l_lipcorner_puller_x_upperlip_tightener', ('face_079_l_lipcorner_puller', 'face_063_l_upperlip_tightener')),
    ('HEAD', 'face_368_r_lipcorner_puller_x_upperlip_tightener', ('face_080_r_lipcorner_puller', 'face_064_r_upperlip_tightener')),
    ('HEAD', 'face_369_l_lipcorner_puller_x_lowerlip_tightener', ('face_079_l_lipcorner_puller', 'face_061_l_lowerlip_tightener')),
    ('HEAD', 'face_370_r_lipcorner_puller_x_lowerlip_tightener', ('face_080_r_lipcorner_puller', 'face_062_r_lowerlip_tightener')),
    ('HEAD', 'face_371_jaw_open_close_x_l_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_372_jaw_open_close_x_r_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_373_jaw_open_close_x_l_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_079_l_lipcorner_puller')),
    ('HEAD', 'face_374_jaw_open_close_x_r_lipcorner_puller_plus2', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_080_r_lipcorner_puller')),
    ('HEAD', 'face_387_l_lowerlip_depressor_x_jaw_open_close_plus4', ('face_077_l_lowerlip_depressor', ('face_039_jaw_open', 'face_035_jaw_close'))),
    ('HEAD', 'face_388_r_lowerlip_depressor_x_jaw_open_close_plus4', ('face_078_r_lowerlip_depressor', ('face_039_jaw_open', 'face_035_jaw_close'))),
    ('HEAD', 'face_389_jaw_open_close_x_l_upperlip_raiser_plus4', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_017_l_upperlip_raiser')),
    ('HEAD', 'face_390_jaw_open_close_x_r_upperlip_raiser_plus4', (('face_039_jaw_open', 'face_035_jaw_close'), 'face_016_r_upperlip_raiser')),
    ('HEAD', 'face_391_r_cheek_suck_x_upperlip_pucker', ('face_012_r_cheek_suck', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_392_l_cheek_suck_x_upperlip_pucker', ('face_013_l_cheek_suck', 'face_053_l_upperlip_pucker')),
    ('HEAD', 'face_393_r_cheek_suck_x_lowerlip_pucker', ('face_012_r_cheek_suck', 'face_052_r_lowerlip_pucker')),
    ('HEAD', 'face_394_l_cheek_suck_x_lowerlip_pucker', ('face_013_l_cheek_suck', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_395_jaw_open_x_r_cheek_suck_x_r_upperlip_pucker', ('face_039_jaw_open', 'face_012_r_cheek_suck', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_396_jaw_open_x_l_cheek_suck_x_l_upperlip_pucker', ('face_039_jaw_open', 'face_013_l_cheek_suck', 'face_053_l_upperlip_pucker')),
    ('HEAD', 'face_397_jaw_open_x_r_cheek_suck_x_r_lowerlip_pucker', ('face_039_jaw_open', 'face_012_r_cheek_suck', 'face_052_r_lowerlip_pucker')),
    ('HEAD', 'face_398_jaw_open_x_l_cheek_suck_x_l_lowerlip_pucker', ('face_039_jaw_open', 'face_013_l_cheek_suck', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_399_l_upperlip_pucker_x_upperlip_funnel', ('face_053_l_upperlip_pucker', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_400_r_upperlip_funnel_x_upperlip_pucker', ('face_046_r_upperlip_funnel', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_401_l_lowerlip_funnel_x_lowerlip_pucker', ('face_043_l_lowerlip_funnel', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_402_r_lowerlip_pucker_x_lowerlip_funnel', ('face_052_r_lowerlip_pucker', 'face_044_r_lowerlip_funnel')),
    ('HEAD', 'face_403_mouth_up_x_l_upperlip_pucker', ('face_083_mouth_up', 'face_053_l_upperlip_pucker')),
    ('HEAD', 'face_404_mouth_up_x_r_upperlip_pucker', ('face_083_mouth_up', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_405_mouth_up_x_l_lowerlip_pucker', ('face_083_mouth_up', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_406_mouth_up_x_r_lowerlip_pucker', ('face_083_mouth_up', 'face_052_r_lowerlip_pucker')),
    ('HEAD', 'face_407_l_lowerlip_funnel_x_lowerlip_pucker', ('face_043_l_lowerlip_funnel', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_408_r_lowerlip_pucker_x_lowerlip_funnel', ('face_052_r_lowerlip_pucker', 'face_044_r_lowerlip_funnel')),
    ('HEAD', 'face_409_l_upperlip_pucker_x_upperlip_funnel', ('face_053_l_upperlip_pucker', 'face_045_l_upperlip_funnel')),
    ('HEAD', 'face_410_r_upperlip_funnel_x_upperlip_pucker', ('face_046_r_upperlip_funnel', 'face_054_r_upperlip_pucker')),
    ('HEAD', 'face_411_r_upperlip_raiser_x_upperlip_tightener', ('face_016_r_upperlip_raiser', 'face_064_r_upperlip_tightener')),
    ('HEAD', 'face_412_l_upperlip_raiser_x_upperlip_tightener', ('face_017_l_upperlip_raiser', 'face_063_l_upperlip_tightener')),
    ('HEAD', 'face_413_r_lowerlip_depressor_x_lowerlip_tightener', ('face_078_r_lowerlip_depressor', 'face_062_r_lowerlip_tightener')),
    ('HEAD', 'face_414_l_lowerlip_depressor_x_lowerlip_tightener', ('face_077_l_lowerlip_depressor', 'face_061_l_lowerlip_tightener')),
    ('HEAD', 'face_415_r_upperlip_funnel_x_upperlip_tightener', ('face_046_r_upperlip_funnel', 'face_064_r_upperlip_tightener')),
    ('HEAD', 'face_416_l_upperlip_funnel_x_upperlip_tightener', ('face_045_l_upperlip_funnel', 'face_063_l_upperlip_tightener')),
    ('HEAD', 'face_417_r_lowerlip_funnel_x_lowerlip_tightener', ('face_044_r_lowerlip_funnel', 'face_062_r_lowerlip_tightener')),
    ('HEAD', 'face_418_l_lowerlip_funnel_x_lowerlip_tightener', ('face_043_l_lowerlip_funnel', 'face_061_l_lowerlip_tightener')),
    ('HEAD', 'face_419_r_upperlip_pucker_x_upperlip_tightener', ('face_054_r_upperlip_pucker', 'face_064_r_upperlip_tightener')),
    ('HEAD', 'face_420_l_upperlip_pucker_x_upperlip_tightener', ('face_053_l_upperlip_pucker', 'face_063_l_upperlip_tightener')),
    ('HEAD', 'face_421_r_lowerlip_pucker_x_lowerlip_tightener', ('face_052_r_lowerlip_pucker', 'face_062_r_lowerlip_tightener')),
    ('HEAD', 'face_422_l_lowerlip_tightener_x_lowerlip_pucker', ('face_061_l_lowerlip_tightener', 'face_051_l_lowerlip_pucker')),
    ('HEAD', 'face_430_l_upperlip_raiser_x_nose_wrinkler', ('face_017_l_upperlip_raiser', 'face_018_l_nose_wrinkler')),
    ('HEAD', 'face_431_r_upperlip_raiser_x_nose_wrinkler', ('face_016_r_upperlip_raiser', 'face_019_r_nose_wrinkler')),
    ('TEETH', 'face_310_jaw_lr_x_jaw_open_close_plus3', ('face_038_jaw_left', ('face_039_jaw_open', 'face_035_jaw_close'))),
    ('TEETH', 'face_311_jaw_lr_x_jaw_open_close_plus3', ('face_040_jaw_right', ('face_039_jaw_open', 'face_035_jaw_close'))),
)


def parse_args(argv: list[str]) -> dict:
    """Parse CLI arguments after `--` (or ARGS in the Scripting tab)."""
    opts = {
        "model": None,
        "save": None,
        "rig_name": "FaceRig",
        "board_side": "left",
        "no_eyes": False,
    }
    it = iter(argv)
    for arg in it:
        if arg == "--save":
            try:
                opts["save"] = next(it)
            except StopIteration:
                raise SystemExit("--save requires a file path")
        elif arg == "--rig-name":
            try:
                opts["rig_name"] = next(it)
            except StopIteration:
                raise SystemExit("--rig-name requires a name")
        elif arg == "--board-side":
            try:
                side = next(it).lower()
            except StopIteration:
                raise SystemExit("--board-side requires 'left' or 'right'")
            if side not in ("left", "right"):
                raise SystemExit("--board-side must be 'left' or 'right'")
            opts["board_side"] = side
        elif arg == "--no-eyes":
            opts["no_eyes"] = True
        elif arg in ("-h", "--help"):
            print(__doc__)
            raise SystemExit(0)
        elif arg.startswith("-"):
            raise SystemExit(f"unknown option: {arg}")
        elif opts["model"] is None:
            opts["model"] = arg
        else:
            raise SystemExit(f"unexpected positional argument: {arg}")
    return opts


def control_bone_limits(direct_drivers=DIRECT_DRIVERS) -> dict[str, dict[str, tuple[float, float]]]:
    """Derive exact per-bone local travel limits from the direct driver table.

    Returns `{bone_name: {transform_type: (min_val, max_val)}}`.
    Every unused local axis stays locked at 0.0 when building the rig.
    """
    limits: dict[str, dict[str, list[float]]] = {}
    for _role, _key, bone, ttype, scale in direct_drivers:
        travel = ROT_TRAVEL if ttype.startswith("ROT_") else SLIDER_TRAVEL
        lo, hi = limits.setdefault(bone, {}).setdefault(ttype, [0.0, 0.0])
        if scale > 0.0:
            hi = max(hi, travel)
        elif scale < 0.0:
            lo = min(lo, -travel)
        limits[bone][ttype] = [lo, hi]
    return {b: {t: (v[0], v[1]) for t, v in axes.items()} for b, axes in limits.items()}


def control_bone_roll(bone_name: str) -> float:
    """Return local bone roll (radians) for a vertical (+Z) control bone.

    Left (`.L`) and centre controls get roll `-pi/2` so local `+X = forward (-Y)`,
    `+Y = up (+Z)`, `+Z = character's right (-X)`. Right (`.R`) controls get
    roll `+pi/2` so local `+Z = inward (+X)` — mirroring every `.R` slider
    symmetrically with its `.L` partner.
    """
    return math.pi * 0.5 if bone_name.endswith(".R") else -math.pi * 0.5


def build_corrective_spec(terms: tuple) -> tuple[str, list[tuple[str, str]]]:
    """Build `(expression, [(var_name, source_key), ...])` for a corrective driver."""
    expr_parts: list[str] = []
    variables: list[tuple[str, str]] = []
    for ti, term in enumerate(terms):
        if isinstance(term, tuple):
            vnames = []
            for j, src_key in enumerate(term):
                vn = f"v{ti}_{j}"
                vnames.append(vn)
                variables.append((vn, src_key))
            expr_parts.append(f"min(1,max(0,max({','.join(vnames)})))")
        else:
            vn = f"v{ti}_0"
            variables.append((vn, term))
            expr_parts.append(f"min(1,max(0,{vn}))")
    return "1*" + "*".join(expr_parts), variables


def classify_mesh_candidates(
    mesh_keys: list[tuple[str, set[str]]],
) -> tuple[str | None, str | None]:
    """Pick `(head_name, teeth_name)` from `[(mesh_name, shape_key_names), ...]`.

    Works on any exported SixNG character without relying on character-specific
    mesh names:
    - Head: mesh with the most `face_*` shape keys (preferring non-teeth names).
    - Teeth (optional): another mesh with `face_*` shape keys whose name
      contains `teeth` or has a small jaw-driver subset (<= 30 `face_*` keys).
    """
    scored: list[tuple[int, bool, bool, str]] = []
    for name, keys in mesh_keys:
        face_count = sum(1 for k in keys if k.startswith("face_"))
        if face_count == 0:
            continue
        low = name.lower()
        is_teeth = "teeth" in low
        is_head = "head" in low and not is_teeth
        scored.append((face_count, is_head, is_teeth, name))
    if not scored:
        return None, None
    head_cands = [s for s in scored if not s[2]] or scored
    head_cands.sort(key=lambda s: (s[0], s[1], s[3]), reverse=True)
    head_name = head_cands[0][3]

    teeth_cands = [s for s in scored if s[3] != head_name and (s[2] or s[0] <= 30)]
    teeth_cands.sort(key=lambda s: (s[2], s[0], s[3]), reverse=True)
    teeth_name = teeth_cands[0][3] if teeth_cands else None
    return head_name, teeth_name


def filter_drivers(
    head_keys: set[str],
    teeth_keys: set[str],
    direct_drivers=DIRECT_DRIVERS,
    corrective_drivers=CORRECTIVE_DRIVERS,
) -> tuple[list[tuple], list[tuple], list[str]]:
    """Filter direct and corrective drivers to keys present on this character."""
    role_keys = {"HEAD": head_keys, "TEETH": teeth_keys}
    kept_direct = []
    kept_corrective = []
    skipped: list[str] = []

    for row in direct_drivers:
        role, key, _bone, _ttype, _scale = row
        avail = role_keys[role]
        if not avail:
            continue
        if key not in avail:
            skipped.append(f"{role}: missing shape key {key}")
            continue
        kept_direct.append(row)

    for row in corrective_drivers:
        role, key, terms = row
        avail = role_keys[role]
        if not avail:
            continue
        if key not in avail:
            skipped.append(f"{role}: missing shape key {key}")
            continue
        missing_deps = []
        for term in terms:
            deps = term if isinstance(term, tuple) else (term,)
            for dep in deps:
                if dep not in head_keys:
                    missing_deps.append(dep)
        if missing_deps:
            skipped.append(
                f"{role}: skipped {key} (missing HEAD dependency: {', '.join(sorted(set(missing_deps)))})"
            )
            continue
        kept_corrective.append(row)

    return kept_direct, kept_corrective, skipped


def format_direct_expr(scale: float) -> str:
    """Format a Blender driver expression matching `scale * var` cleanly."""
    mag = int(scale) if float(int(scale)) == scale else scale
    if mag < 0:
        return f"-var * {abs(mag)}"
    return f"var * {mag}"


# ---------------------------------------------------------------------------
# Blender integration (imported lazily so unit tests run without Blender)
# ---------------------------------------------------------------------------


def _ensure_bpy():
    import bpy  # type: ignore
    from mathutils import Vector  # type: ignore

    return bpy, Vector


def _find_head_bone(main_rig) -> str | None:
    for name in MAIN_HEAD_BONES:
        if name in main_rig.pose.bones:
            return name
    return None


def _meshes_for_armature(bpy, main_rig) -> list:
    out = []
    for ob in bpy.data.objects:
        if ob.type != "MESH" or ob.data is None or ob.data.shape_keys is None:
            continue
        bound = ob.parent == main_rig or any(
            m.type == "ARMATURE" and m.object == main_rig for m in ob.modifiers
        )
        if bound:
            out.append(ob)
    return out


def _armature_of_object(obj):
    if obj is None:
        return None
    if obj.type == "ARMATURE":
        return obj
    if obj.parent is not None and obj.parent.type == "ARMATURE":
        return obj.parent
    for mod in getattr(obj, "modifiers", ()):
        if mod.type == "ARMATURE" and mod.object is not None:
            return mod.object
    return None


def detect_character_targets(
    bpy,
    main_rig=None,
    head_mesh=None,
    teeth_mesh=None,
) -> tuple:
    """Auto-detect `(main_rig, head_mesh, teeth_mesh)` in the current Blender scene."""
    if main_rig is None:
        active_arm = _armature_of_object(getattr(bpy.context, "active_object", None))
        if active_arm is not None and _find_head_bone(active_arm):
            main_rig = active_arm
        else:
            for sel in getattr(bpy.context, "selected_objects", ()):
                sel_arm = _armature_of_object(sel)
                if sel_arm is not None and _find_head_bone(sel_arm):
                    main_rig = sel_arm
                    break
        if main_rig is None:
            cands = [
                ob
                for ob in bpy.context.scene.objects
                if ob.type == "ARMATURE" and _find_head_bone(ob)
            ]
            if len(cands) == 1:
                main_rig = cands[0]
            elif cands:
                # Prefer the armature with the most face_* shape keys on bound meshes.
                cands.sort(
                    key=lambda arm: sum(
                        sum(1 for k in m.data.shape_keys.key_blocks.keys() if k.startswith("face_"))
                        for m in _meshes_for_armature(bpy, arm)
                    ),
                    reverse=True,
                )
                main_rig = cands[0]

    if main_rig is not None and (head_mesh is None or teeth_mesh is None):
        bound = _meshes_for_armature(bpy, main_rig)
        if not bound:
            # Fallback to any mesh with shape keys in the scene.
            bound = [
                ob
                for ob in bpy.context.scene.objects
                if ob.type == "MESH" and ob.data and ob.data.shape_keys
            ]
        by_name = {ob.name: ob for ob in bound}
        auto_head, auto_teeth = classify_mesh_candidates(
            [(ob.name, set(ob.data.shape_keys.key_blocks.keys())) for ob in bound]
        )
        if head_mesh is None and auto_head:
            head_mesh = by_name.get(auto_head)
        if teeth_mesh is None and auto_teeth:
            teeth_mesh = by_name.get(auto_teeth)

    return main_rig, head_mesh, teeth_mesh


def _make_wire_mesh(bpy, name: str, verts: list[tuple[float, float, float]], edges: list[tuple[int, int]]):
    mesh = bpy.data.meshes.get(name)
    if mesh is None:
        mesh = bpy.data.meshes.new(name)
    else:
        mesh.clear_geometry()
    mesh.from_pydata(verts, edges, [])
    mesh.update()
    ob = bpy.data.objects.get(name)
    if ob is None:
        ob = bpy.data.objects.new(name, mesh)
    else:
        ob.data = mesh
    return ob


def _create_widget_objects(
    bpy,
    rig_name: str,
    limits: dict[str, dict[str, tuple[float, float]]],
    board_offset: tuple[float, float, float],
) -> tuple[dict[str, object], object]:
    """Create clean procedural wireframe custom-shape meshes in a hidden collection."""
    col_name = f"{WIDGET_COLLECTION_PREFIX}{rig_name}"
    wgt_col = bpy.data.collections.get(col_name)
    if wgt_col is None:
        wgt_col = bpy.data.collections.new(col_name)
        bpy.context.scene.collection.children.link(wgt_col)

    def link_hidden(ob):
        if ob.name not in wgt_col.objects:
            wgt_col.objects.link(ob)
        ob.hide_viewport = True
        ob.hide_render = True

    # 1. Diamond handle for 1D/2D translation sliders (sized in bone-local space;
    #    remember bone length = 0.015 so scale ~1 gives a crisp ~4 mm handle).
    r = 0.28
    dot = _make_wire_mesh(
        bpy,
        f"{WIDGET_COLLECTION_PREFIX}{rig_name}_Dot",
        [
            (0.0, r, 0.0),
            (0.0, 0.0, r),
            (0.0, -r, 0.0),
            (0.0, 0.0, -r),
            (r * 0.4, 0.0, 0.0),
            (-r * 0.4, 0.0, 0.0),
        ],
        [(0, 1), (1, 2), (2, 3), (3, 0), (4, 0), (4, 2), (5, 0), (5, 2)],
    )
    link_hidden(dot)

    # 2. Arrowed handle for Lip controls supporting both LOC_Y and ROT_Z.
    rot = _make_wire_mesh(
        bpy,
        f"{WIDGET_COLLECTION_PREFIX}{rig_name}_Rot",
        [
            (0.0, r, 0.0),
            (0.0, 0.0, r * 1.25),
            (0.0, -r, 0.0),
            (0.0, 0.0, -r * 1.25),
            (r * 0.7, r * 0.35, 0.0),
            (-r * 0.7, r * 0.35, 0.0),
            (r * 0.7, -r * 0.35, 0.0),
            (-r * 0.7, -r * 0.35, 0.0),
        ],
        [(0, 1), (1, 2), (2, 3), (3, 0), (4, 5), (6, 7), (4, 6), (5, 7)],
    )
    link_hidden(rot)

    # 3. Eye target crosshair ring (in XZ plane perpendicular to bone +Y).
    n_seg = 12
    er = 0.75
    e_verts = [
        (er * math.cos(2.0 * math.pi * i / n_seg), 0.0, er * math.sin(2.0 * math.pi * i / n_seg))
        for i in range(n_seg)
    ] + [(-er * 1.3, 0.0, 0.0), (er * 1.3, 0.0, 0.0), (0.0, 0.0, -er * 1.3), (0.0, 0.0, er * 1.3)]
    e_edges = [(i, (i + 1) % n_seg) for i in range(n_seg)] + [(n_seg, n_seg + 1), (n_seg + 2, n_seg + 3)]
    eye = _make_wire_mesh(bpy, f"{WIDGET_COLLECTION_PREFIX}{rig_name}_Eye", e_verts, e_edges)
    link_hidden(eye)

    # 4. Wide oval for EyeTargetMaster.
    mr = 1.0
    m_verts = [
        (mr * 1.8 * math.cos(2.0 * math.pi * i / n_seg), 0.0, mr * 0.7 * math.sin(2.0 * math.pi * i / n_seg))
        for i in range(n_seg)
    ]
    m_edges = [(i, (i + 1) % n_seg) for i in range(n_seg)]
    eye_master = _make_wire_mesh(bpy, f"{WIDGET_COLLECTION_PREFIX}{rig_name}_EyeMaster", m_verts, m_edges)
    link_hidden(eye_master)

    # 5. Board frame + per-slider travel tracks on `FaceBoard_Frame` (drawn in
    #    bone-local space of FaceBoard_Frame, which has head at board centre,
    #    length 1.0 along +Z, roll -pi/2 -> local +Y = +Z, local +Z = -X, local +X = -Y).
    f_verts: list[tuple[float, float, float]] = []
    f_edges: list[tuple[int, int]] = []

    def add_rect(x0: float, z0: float, x1: float, z1: float):
        # Convert board-world offsets (dx, dz) into FaceBoard_Frame local coords:
        # local_y = dz, local_z = -dx, local_x = 0.
        i = len(f_verts)
        f_verts.extend([
            (0.0, z0, -x0),
            (0.0, z0, -x1),
            (0.0, z1, -x1),
            (0.0, z1, -x0),
        ])
        f_edges.extend([(i, i + 1), (i + 1, i + 2), (i + 2, i + 3), (i + 3, i)])

    def add_line(x0: float, z0: float, x1: float, z1: float):
        i = len(f_verts)
        f_verts.extend([(0.0, z0, -x0), (0.0, z1, -x1)])
        f_edges.append((i, i + 1))

    # Outer picker frame around all 41 controls.
    add_rect(-0.112, -0.150, 0.112, 0.145)
    # Subtle horizontal section dividers (Brows / Eyes / Nose-Cheek / Lips / Jaw).
    for div_z in (0.095, 0.055, 0.015, -0.105):
        add_line(-0.106, div_z, 0.106, div_z)
    # Per-control travel slot box / track.
    for bone_name, (bx, bz) in BOARD_LAYOUT.items():
        axes = limits.get(bone_name, {})
        ymin, ymax = axes.get("LOC_Y", (0.0, 0.0))
        zmin, zmax = axes.get("LOC_Z", (0.0, 0.0))
        # Map local Z to board X: for .R bones local +Z = +X, for .L/centre local +Z = -X.
        if bone_name.endswith(".R"):
            xmin, xmax = zmin, zmax
        else:
            xmin, xmax = -zmax, -zmin
        pad = 0.0022
        if xmin == xmax and ymin == ymax:
            continue
        if xmin == xmax:
            # 1D vertical track
            add_line(bx, bz + ymin, bx, bz + ymax)
            add_line(bx - pad, bz, bx + pad, bz)
        elif ymin == ymax:
            # 1D horizontal track
            add_line(bx + xmin, bz, bx + xmax, bz)
            add_line(bx, bz - pad, bx, bz + pad)
        else:
            # 2D joystick box
            add_rect(bx + xmin, bz + ymin, bx + xmax, bz + ymax)

    board = _make_wire_mesh(bpy, f"{WIDGET_COLLECTION_PREFIX}{rig_name}_Board", f_verts, f_edges)
    link_hidden(board)

    wgt_col.hide_viewport = True
    wgt_col.hide_render = True
    for scene in bpy.data.scenes:
        for vl in scene.view_layers:
            for lc in vl.layer_collection.children:
                if lc.collection == wgt_col:
                    lc.hide_viewport = True

    widgets = {
        "dot": dot,
        "rot": rot,
        "eye": eye,
        "eye_master": eye_master,
        "board": board,
    }
    return widgets, wgt_col


def _set_bone_palette(pb, palette: str):
    if hasattr(pb, "color") and hasattr(pb.color, "palette"):
        try:
            pb.color.palette = palette
        except Exception:
            pass


def build_procedural_facerig(
    bpy,
    Vector,
    main_rig,
    rig_name: str = "FaceRig",
    board_side: str = "left",
    with_eyes: bool = True,
):
    """Procedurally construct the `FaceRig` armature aligned to `main_rig`."""
    bpy.context.view_layer.update()
    head_bone_name = _find_head_bone(main_rig)
    if head_bone_name is None:
        raise RuntimeError("Main armature is missing SKEL_Head / BM_Head")
    head_pb = main_rig.pose.bones[head_bone_name]
    head_pos = main_rig.matrix_world @ head_pb.head

    # Remove any previous FaceRig generated for this exact rig_name if re-running.
    old = bpy.data.objects.get(rig_name)
    if old is not None and old.type == "ARMATURE" and old.get("_sixng_facerig"):
        bpy.data.objects.remove(old, do_unlink=True)

    arm_data = bpy.data.armatures.new(rig_name)
    arm_data.display_type = "WIRE"
    rig = bpy.data.objects.new(rig_name, arm_data)
    rig.show_in_front = True
    rig["_sixng_facerig"] = True
    bpy.context.scene.collection.objects.link(rig)

    # Read evaluated world positions of eyeballs (if present).
    eye_world: dict[str, tuple] = {}
    if with_eyes:
        for main_eye, _track, _tgt, _dir in EYE_TARGETS:
            pb = main_rig.pose.bones.get(main_eye)
            if pb is not None:
                h_w = main_rig.matrix_world @ pb.head
                t_w = main_rig.matrix_world @ pb.tail
                dir_w = (t_w - h_w)
                if dir_w.length < 1e-4:
                    dir_w = Vector((0.0, -0.05, 0.0))
                else:
                    dir_w = dir_w.normalized() * 0.05
                eye_world[main_eye] = (h_w, h_w + dir_w)

    side_sign = 1.0 if board_side == "left" else -1.0
    board_center = head_pos + Vector((0.26 * side_sign, -0.04, 0.05))
    limits = control_bone_limits()

    # Build bones in Edit Mode.
    bpy.ops.object.select_all(action="DESELECT")
    rig.select_set(True)
    bpy.context.view_layer.objects.active = rig
    bpy.ops.object.mode_set(mode="EDIT")
    ebones = arm_data.edit_bones

    # Root bone aligned with head_pb so Copy Transforms has zero rest-pose offset.
    root_eb = ebones.new(ROOT_BONE)
    root_eb.head = head_pos.copy()
    head_tail_w = main_rig.matrix_world @ head_pb.tail
    root_dir = head_tail_w - head_pos
    root_eb.tail = head_pos + (root_dir if root_dir.length > 1e-4 else Vector((0.0, 0.0, 0.05)))
    # Align root_eb's matrix orientation to head_pb (unit scale) so Copy Transforms is identity at rest.
    head_mat = (main_rig.matrix_world @ head_pb.matrix).normalized()
    root_eb.matrix = head_mat
    root_eb.length = max(root_dir.length, 0.05)

    # Static visual board frame bone (length 1.0 so custom shape coordinates are exact metres).
    frame_eb = ebones.new(BOARD_FRAME_BONE)
    frame_eb.head = board_center.copy()
    frame_eb.tail = board_center + Vector((0.0, 0.0, 1.0))
    frame_eb.roll = -math.pi * 0.5
    frame_eb.parent = root_eb
    frame_eb.use_deform = False

    # 41 facial control bones.
    ctrl_len = 0.015
    for bone_name, (bx, bz) in BOARD_LAYOUT.items():
        eb = ebones.new(bone_name)
        pos = board_center + Vector((bx, 0.0, bz))
        eb.head = pos
        eb.tail = pos + Vector((0.0, 0.0, ctrl_len))
        eb.roll = control_bone_roll(bone_name)
        eb.parent = root_eb
        eb.use_deform = False

    # 3D Eye Aim Rig (when eyeballs exist).
    has_eyes = bool(eye_world)
    if has_eyes:
        eye_heads = [v[0] for v in eye_world.values()]
        mid_eye = sum(eye_heads, Vector((0.0, 0.0, 0.0))) / len(eye_heads)
        master_pos = mid_eye + Vector((0.0, -0.35, 0.0))
        master_eb = ebones.new(EYE_MASTER_BONE)
        master_eb.head = master_pos
        master_eb.tail = master_pos + Vector((0.0, -0.04, 0.0))
        master_eb.roll = 0.0
        master_eb.parent = root_eb
        master_eb.use_deform = False

        for main_eye, track_name, tgt_name, _dir_name in EYE_TARGETS:
            if main_eye not in eye_world:
                continue
            eh, et = eye_world[main_eye]
            pb_main = main_rig.pose.bones[main_eye]
            tr_eb = ebones.new(track_name)
            tr_eb.head = eh.copy()
            tr_eb.tail = et.copy()
            # Copy exact rest orientation (unit-normalised) from FB_*_Eyeball so
            # Copy Rotation introduces zero rest-pose jump.
            eye_mat = (main_rig.matrix_world @ pb_main.matrix).normalized()
            tr_eb.matrix = eye_mat
            tr_eb.length = 0.05
            tr_eb.parent = root_eb
            tr_eb.use_deform = False

            t_pos = eh + Vector((0.0, -0.35, 0.0))
            tg_eb = ebones.new(tgt_name)
            tg_eb.head = t_pos
            tg_eb.tail = t_pos + Vector((0.0, -0.025, 0.0))
            tg_eb.roll = 0.0
            tg_eb.parent = master_eb
            tg_eb.use_deform = False

    bpy.ops.object.mode_set(mode="OBJECT")

    # Create wireframe widget shapes and configure Pose Mode constraints, limits, and colours.
    widgets, wgt_col = _create_widget_objects(
        bpy, rig_name, limits, (board_center.x, board_center.y, board_center.z)
    )

    frame_pb = rig.pose.bones[BOARD_FRAME_BONE]
    frame_pb.custom_shape = widgets["board"]
    frame_pb.lock_location = (True, True, True)
    frame_pb.lock_rotation = (True, True, True)
    frame_pb.lock_scale = (True, True, True)
    _set_bone_palette(frame_pb, "THEME10")

    root_pb = rig.pose.bones[ROOT_BONE]
    if head_bone_name == "SKEL_Head":
        c_root = root_pb.constraints.new("COPY_TRANSFORMS")
        c_root.name = f"{CONSTRAINT_PREFIX}Head"
        c_root.target = main_rig
        c_root.subtarget = head_bone_name
    else:
        # BM_Head can carry head-scale != 1.0; copy location + rotation only so
        # board slider travel remains calibrated to exact metres.
        c_loc = root_pb.constraints.new("COPY_LOCATION")
        c_loc.name = f"{CONSTRAINT_PREFIX}HeadLoc"
        c_loc.target = main_rig
        c_loc.subtarget = head_bone_name
        c_rot = root_pb.constraints.new("COPY_ROTATION")
        c_rot.name = f"{CONSTRAINT_PREFIX}HeadRot"
        c_rot.target = main_rig
        c_rot.subtarget = head_bone_name
    _set_bone_palette(root_pb, "THEME10")

    for bone_name in BOARD_LAYOUT:
        pb = rig.pose.bones[bone_name]
        axes = limits.get(bone_name, {})
        has_rot = "ROT_Z" in axes
        pb.rotation_mode = "XYZ"
        pb.custom_shape = widgets["rot"] if has_rot else widgets["dot"]
        pb.lock_scale = (True, True, True)
        pb.lock_location = (
            "LOC_X" not in axes,
            "LOC_Y" not in axes,
            "LOC_Z" not in axes,
        )
        pb.lock_rotation = (True, True, not has_rot)

        # Exact local travel limits so dragging stays inside 0..1 shape-key range.
        lim_loc = pb.constraints.new("LIMIT_LOCATION")
        lim_loc.name = f"{CONSTRAINT_PREFIX}LimitLoc"
        lim_loc.owner_space = "LOCAL"
        lim_loc.use_transform_limit = True
        for axis_char, key in (("x", "LOC_X"), ("y", "LOC_Y"), ("z", "LOC_Z")):
            lo, hi = axes.get(key, (0.0, 0.0))
            setattr(lim_loc, f"use_min_{axis_char}", True)
            setattr(lim_loc, f"use_max_{axis_char}", True)
            setattr(lim_loc, f"min_{axis_char}", lo)
            setattr(lim_loc, f"max_{axis_char}", hi)

        if has_rot:
            lo, hi = axes["ROT_Z"]
            lim_rot = pb.constraints.new("LIMIT_ROTATION")
            lim_rot.name = f"{CONSTRAINT_PREFIX}LimitRot"
            lim_rot.owner_space = "LOCAL"
            lim_rot.use_transform_limit = True
            lim_rot.use_limit_x = True
            lim_rot.use_limit_y = True
            lim_rot.use_limit_z = True
            lim_rot.min_z = lo
            lim_rot.max_z = hi

        if bone_name.endswith(".L"):
            _set_bone_palette(pb, "THEME04")
        elif bone_name.endswith(".R"):
            _set_bone_palette(pb, "THEME01")
        else:
            _set_bone_palette(pb, "THEME09")

    # Configure EyeTrack.L/R, EyeTarget.L/R, and main armature eyeball constraints.
    eye_constraints_added = 0
    if has_eyes:
        master_pb = rig.pose.bones[EYE_MASTER_BONE]
        master_pb.custom_shape = widgets["eye_master"]
        master_pb.lock_rotation = (True, True, True)
        master_pb.lock_scale = (True, True, True)
        _set_bone_palette(master_pb, "THEME03")

        for main_eye, track_name, tgt_name, dir_name in EYE_TARGETS:
            if main_eye not in eye_world:
                continue
            tg_pb = rig.pose.bones[tgt_name]
            tg_pb.custom_shape = widgets["eye"]
            tg_pb.lock_rotation = (True, True, True)
            tg_pb.lock_scale = (True, True, True)
            _set_bone_palette(tg_pb, "THEME03")

            tr_pb = rig.pose.bones[track_name]
            tr_pb.rotation_mode = "XYZ"
            c_dt = tr_pb.constraints.new("DAMPED_TRACK")
            c_dt.name = f"{CONSTRAINT_PREFIX}Aim"
            c_dt.target = rig
            c_dt.subtarget = tgt_name
            c_dt.track_axis = "TRACK_Y"

            # Also let the 2D EyeDir slider add +-40 deg yaw / +-30 deg pitch
            # (the game's own range) onto EyeTrack so artists can animate eyes
            # from either the 2D board or 3D targets.
            c_tr = tr_pb.constraints.new("TRANSFORM")
            c_tr.name = f"{CONSTRAINT_PREFIX}DirDrive"
            c_tr.target = rig
            c_tr.subtarget = dir_name
            c_tr.owner_space = "LOCAL"
            c_tr.target_space = "LOCAL"
            c_tr.map_from = "LOCATION"
            c_tr.map_to = "ROTATION"
            c_tr.use_motion_extrapolate = False
            c_tr.from_min_y = -SLIDER_TRAVEL
            c_tr.from_max_y = SLIDER_TRAVEL
            c_tr.from_min_z = -SLIDER_TRAVEL
            c_tr.from_max_z = SLIDER_TRAVEL
            # On FB_*_Eyeball: local +X = left, +Y = forward, +Z = down.
            # Pitch up (+dir Y) rotates around +X by +30 deg.
            # Yaw right/inward (+dir Z on .L, -dir Z on .R): rotating around +Z (down)
            # by +angle turns +Y (forward) toward -X (character's right).
            c_tr.map_to_x_from = "Y"
            c_tr.map_to_z_from = "Z"
            c_tr.to_min_x_rot = -EYE_PITCH_MAX
            c_tr.to_max_x_rot = EYE_PITCH_MAX
            if track_name.endswith(".L"):
                c_tr.to_min_z_rot = -EYE_YAW_MAX
                c_tr.to_max_z_rot = EYE_YAW_MAX
            else:
                c_tr.to_min_z_rot = EYE_YAW_MAX
                c_tr.to_max_z_rot = -EYE_YAW_MAX
            if hasattr(c_tr, "mix_mode_rot"):
                c_tr.mix_mode_rot = "AFTER"

            # Constrain main armature's FB_*_Eyeball to follow EyeTrack.*.
            main_pb = main_rig.pose.bones[main_eye]
            cname = f"{CONSTRAINT_PREFIX}Eyeball"
            for old_c in list(main_pb.constraints):
                if old_c.name == cname:
                    main_pb.constraints.remove(old_c)
            c_rot = main_pb.constraints.new("COPY_ROTATION")
            c_rot.name = cname
            c_rot.target = rig
            c_rot.subtarget = track_name
            c_rot.owner_space = "WORLD"
            c_rot.target_space = "WORLD"
            eye_constraints_added += 1

    return rig, wgt_col, eye_constraints_added


def _clear_matching_drivers(key_data, key_names: set[str]):
    if not key_data.animation_data:
        return
    targets = {f'key_blocks["{k}"].value' for k in key_names}
    for fc in list(key_data.animation_data.drivers):
        if fc.data_path in targets:
            key_data.driver_remove(fc.data_path, fc.array_index)


def install_facerig_drivers(rig, head_mesh, teeth_mesh=None) -> dict:
    """Install all available direct and corrective facial drivers onto head & teeth."""
    if head_mesh is None or head_mesh.type != "MESH" or head_mesh.data.shape_keys is None:
        raise RuntimeError("Head mesh must be a MESH with facial shape keys")
    if teeth_mesh is not None and (
        teeth_mesh == head_mesh
        or teeth_mesh.type != "MESH"
        or teeth_mesh.data.shape_keys is None
        or teeth_mesh.data.shape_keys == head_mesh.data.shape_keys
    ):
        teeth_mesh = None

    head_sk = head_mesh.data.shape_keys
    teeth_sk = teeth_mesh.data.shape_keys if teeth_mesh is not None else None
    head_keys = set(head_sk.key_blocks.keys())
    teeth_keys = set(teeth_sk.key_blocks.keys()) if teeth_sk is not None else set()

    kept_direct, kept_corrective, skipped = filter_drivers(head_keys, teeth_keys)

    _clear_matching_drivers(
        head_sk,
        {r[1] for r in kept_direct if r[0] == "HEAD"}
        | {r[1] for r in kept_corrective if r[0] == "HEAD"},
    )
    if teeth_sk is not None:
        _clear_matching_drivers(
            teeth_sk,
            {r[1] for r in kept_direct if r[0] == "TEETH"}
            | {r[1] for r in kept_corrective if r[0] == "TEETH"},
        )

    role_sk = {"HEAD": head_sk, "TEETH": teeth_sk}
    head_count = 0
    teeth_count = 0

    for role, key, bone, ttype, scale in kept_direct:
        sk = role_sk[role]
        kb = sk.key_blocks[key]
        fc = kb.driver_add("value")
        drv = fc.driver
        drv.type = "SCRIPTED"
        drv.use_self = False
        for v in list(drv.variables):
            drv.variables.remove(v)
        var = drv.variables.new()
        var.type = "TRANSFORMS"
        var.name = "var"
        tgt = var.targets[0]
        tgt.id = rig
        tgt.bone_target = bone
        tgt.transform_type = ttype
        tgt.transform_space = "LOCAL_SPACE"
        tgt.rotation_mode = "AUTO"
        drv.expression = format_direct_expr(scale)
        if role == "HEAD":
            head_count += 1
        else:
            teeth_count += 1

    for role, key, terms in kept_corrective:
        sk = role_sk[role]
        kb = sk.key_blocks[key]
        expr, variables = build_corrective_spec(terms)
        fc = kb.driver_add("value")
        drv = fc.driver
        drv.type = "SCRIPTED"
        drv.use_self = False
        for v in list(drv.variables):
            drv.variables.remove(v)
        for vname, src_key in variables:
            var = drv.variables.new()
            var.type = "SINGLE_PROP"
            var.name = vname
            tgt = var.targets[0]
            tgt.id_type = "KEY"
            tgt.id = head_sk
            tgt.data_path = f'key_blocks["{src_key}"].value'
        drv.expression = expr
        if role == "HEAD":
            head_count += 1
        else:
            teeth_count += 1

    return {
        "head_drivers": head_count,
        "teeth_drivers": teeth_count,
        "total_drivers": head_count + teeth_count,
        "skipped": skipped,
    }


def setup_facerig(
    main_rig=None,
    head_mesh=None,
    teeth_mesh=None,
    rig_name: str = "FaceRig",
    board_side: str = "left",
    with_eyes: bool = True,
) -> dict:
    """High-level entry point: detect targets, build procedural FaceRig, wire drivers."""
    bpy, Vector = _ensure_bpy()
    main_rig, head_mesh, teeth_mesh = detect_character_targets(
        bpy, main_rig=main_rig, head_mesh=head_mesh, teeth_mesh=teeth_mesh
    )
    if main_rig is None:
        raise RuntimeError("No SixNG armature (with SKEL_Head / BM_Head) found in the scene")
    if head_mesh is None:
        raise RuntimeError(f"No head mesh with face_* shape keys found for armature '{main_rig.name}'")

    rig, _wgt_col, eye_count = build_procedural_facerig(
        bpy, Vector, main_rig, rig_name=rig_name, board_side=board_side, with_eyes=with_eyes
    )
    stats = install_facerig_drivers(rig, head_mesh, teeth_mesh)
    bpy.context.view_layer.update()

    stats.update({
        "rig": rig.name,
        "main_rig": main_rig.name,
        "head_mesh": head_mesh.name,
        "teeth_mesh": teeth_mesh.name if teeth_mesh is not None else None,
        "eye_constraints": eye_count,
    })
    return stats


def _write_blender_report(bpy, title: str, lines: list[str]):
    txt = bpy.data.texts.get("SIXNG_FACERIG_REPORT.txt") or bpy.data.texts.new("SIXNG_FACERIG_REPORT.txt")
    txt.clear()
    txt.write(title + "\n")
    for line in lines:
        txt.write("- " + line + "\n")


# ---------------------------------------------------------------------------
# Optional Blender UI Add-on / Sidebar Panel (`View3D > Sidebar > GTA Face Rig`)
# ---------------------------------------------------------------------------


def _define_addon_classes():
    bpy, _ = _ensure_bpy()
    from bpy.props import BoolProperty, EnumProperty, PointerProperty, StringProperty  # type: ignore
    from bpy.types import Operator, Panel, PropertyGroup  # type: ignore

    class SIXNGFaceRigSettings(PropertyGroup):
        rig_name: StringProperty(name="Rig Name", default="FaceRig")
        board_side: EnumProperty(
            name="Board Side",
            items=[
                ("left", "Character Left", "Place facial control board on character's left"),
                ("right", "Character Right", "Place facial control board on character's right"),
            ],
            default="left",
        )
        with_eyes: BoolProperty(
            name="Constrain Eyeballs",
            description="Create 3D EyeTarget aim controls and constrain FB_L/R_Eyeball",
            default=True,
        )
        main_rig: PointerProperty(
            name="Armature",
            description="Optional override; leave blank to auto-detect",
            type=bpy.types.Object,
            poll=lambda _self, ob: ob.type == "ARMATURE",
        )
        head_mesh: PointerProperty(
            name="Head Mesh",
            description="Optional override; leave blank to auto-detect",
            type=bpy.types.Object,
            poll=lambda _self, ob: ob.type == "MESH",
        )
        teeth_mesh: PointerProperty(
            name="Teeth Mesh",
            description="Optional override; leave blank to auto-detect (optional)",
            type=bpy.types.Object,
            poll=lambda _self, ob: ob.type == "MESH",
        )

    class SIXNG_OT_setup_facerig(Operator):
        bl_idname = "sixng.setup_facerig"
        bl_label = "Auto Setup Face Rig"
        bl_description = "Procedurally create a facial control board and wire available facial shape-key drivers"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context):
            p = context.scene.sixng_facerig_settings
            try:
                stats = setup_facerig(
                    main_rig=p.main_rig,
                    head_mesh=p.head_mesh,
                    teeth_mesh=p.teeth_mesh,
                    rig_name=p.rig_name.strip() or "FaceRig",
                    board_side=p.board_side,
                    with_eyes=p.with_eyes,
                )
                lines = [
                    f"Rig: {stats['rig']}",
                    f"Main armature: {stats['main_rig']}",
                    f"Head mesh: {stats['head_mesh']}",
                    f"Teeth mesh: {stats['teeth_mesh'] or '(none)'}",
                    f"Drivers wired: {stats['total_drivers']} (head={stats['head_drivers']}, teeth={stats['teeth_drivers']})",
                    f"Eye constraints: {stats['eye_constraints']}",
                    f"Skipped: {len(stats['skipped'])}",
                ] + stats["skipped"]
                _write_blender_report(bpy, "SixNG Procedural Face Rig: SUCCESS", lines)
                self.report(
                    {"INFO"},
                    f"FaceRig ready: {stats['total_drivers']} drivers wired, {len(stats['skipped'])} skipped",
                )
                return {"FINISHED"}
            except Exception as exc:
                _write_blender_report(bpy, "SixNG Procedural Face Rig: ERROR", [str(exc)])
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}

    class SIXNG_PT_facerig(Panel):
        bl_label = "Face Rig"
        bl_idname = "SIXNG_PT_facerig"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "SixNG"

        def draw(self, context):
            layout = self.layout
            p = context.scene.sixng_facerig_settings
            layout.prop(p, "rig_name")
            layout.prop(p, "board_side")
            layout.prop(p, "with_eyes")
            layout.separator()
            layout.label(text="Targets (blank = auto-detect):")
            layout.prop(p, "main_rig")
            layout.prop(p, "head_mesh")
            layout.prop(p, "teeth_mesh")
            layout.separator()
            layout.operator("sixng.setup_facerig", icon="ARMATURE_DATA")

    return (SIXNGFaceRigSettings, SIXNG_OT_setup_facerig, SIXNG_PT_facerig)


_REGISTERED_CLASSES: tuple = ()


def register():
    global _REGISTERED_CLASSES
    bpy, _ = _ensure_bpy()
    from bpy.props import PointerProperty  # type: ignore

    classes = _define_addon_classes()
    for cls in classes:
        bpy.utils.register_class(cls)
    bpy.types.Scene.sixng_facerig_settings = PointerProperty(type=classes[0])
    _REGISTERED_CLASSES = classes


def unregister():
    global _REGISTERED_CLASSES
    bpy, _ = _ensure_bpy()
    if hasattr(bpy.types.Scene, "sixng_facerig_settings"):
        del bpy.types.Scene.sixng_facerig_settings
    for cls in reversed(_REGISTERED_CLASSES):
        bpy.utils.unregister_class(cls)
    _REGISTERED_CLASSES = ()


def main(argv: list[str] | None = None):
    if argv is None:
        if "--" in sys.argv:
            argv = sys.argv[sys.argv.index("--") + 1 :]
        else:
            argv = list(ARGS)
    opts = parse_args(argv)
    bpy, _ = _ensure_bpy()

    if opts["model"]:
        model_path = os.path.abspath(opts["model"])
        if not os.path.isfile(model_path):
            raise SystemExit(f"model file not found: {model_path}")
        bpy.ops.wm.read_factory_settings(use_empty=True)
        bpy.ops.import_scene.gltf(filepath=model_path)

    stats = setup_facerig(
        rig_name=opts["rig_name"],
        board_side=opts["board_side"],
        with_eyes=not opts["no_eyes"],
    )
    print(
        f"[SixNG FaceRig] Created '{stats['rig']}' for '{stats['main_rig']}' "
        f"(head='{stats['head_mesh']}', teeth='{stats['teeth_mesh']}'; "
        f"{stats['total_drivers']} drivers: {stats['head_drivers']} head + {stats['teeth_drivers']} teeth, "
        f"{stats['eye_constraints']} eye constraints, {len(stats['skipped'])} skipped)"
    )

    if opts["save"]:
        save_path = os.path.abspath(opts["save"])
        os.makedirs(os.path.dirname(save_path), exist_ok=True)
        bpy.ops.wm.save_as_mainfile(filepath=save_path)
        print(f"[SixNG FaceRig] Saved {save_path}")


if __name__ == "__main__":
    # When invoked from CLI (`blender --python scripts/blender_facerig.py -- ...`),
    # run directly; when run inside an interactive GUI Scripting tab without CLI
    # args, also register the sidebar panel for easy re-running.
    try:
        bpy, _ = _ensure_bpy()
        if not bpy.app.background and "--" not in sys.argv:
            try:
                unregister()
            except Exception:
                pass
            register()
    except Exception:
        pass
    main()
