"""Wire native Blender Pose Constraints onto SixNG helper bones (`RB_*`, `MH_*`, `GM_*`, `BM_*`).

    blender --background --python scripts/blender_helper_constraints.py -- \\
        [model.glb] [--clear] [--no-roll] [--no-bend] [--no-correctives] [--gm-orbits] [--save out.blend]

Works on SixNG character armatures exported with `--rig native` (full rig),
`--rig clean`, or `--rig helpers` (and armatures simplified in-scene by
`scripts/blender_simplify_armature.py`), across BOTH unmodified glTF-imported
bones (`BLENDER` bone direction, `+X` along limb) AND re-oriented armatures
(`TEMPERANCE` / `FORTUNE` / manual `+Y`-along-bone orientations).

Why this script exists:
- In-game, GTA VI drives `RB_*` (roll bones), `MH_*` (muscle/joint helpers),
  `GM_*` (garment joint-volume helpers), and `BM_*` body-morph muscles at pose
  time using compiled `RIG0` `PoseDeformation` bytecode, which glTF cannot
  store natively.
- This script wires pure native Blender Pose Constraints (zero Python drivers,
  zero auto-run security popups, zero deform-bone reparenting, zero dependency
  cycles) so limb twist, joint bends, and shoulder/hip/knee muscles deform
  smoothly out of the box while preserving SixNG's crisp joint silhouettes:
  1. **`RB_*` roll chains** (`RB_{L,R}_Wrist01..03`, `RB_{L,R}_Shoulder01..03`,
     `RB_{L,R}_Thigh01..03`, `RB_{L,R}_ThighRoll`, `RB_{L,R}_Hip`, `RB_Neck_1`):
     uses Blender's native quaternion **`TRANSFORM` (`SWING_TWIST_X` /
     `SWING_TWIST_Y` / `SWING_TWIST_Z`)** with dynamically detected longitudinal
     twist axes, isolating pure limb twist with zero Euler swing-to-twist bleed
     during arm raises and thigh lifts across unmodified (`BLENDER`) and
     re-oriented (`TEMPERANCE` / `FORTUNE`) armatures.
  2. **Surface-offset body & garment helpers** (`MH_*` elbow, knee-rear, and
     humerus-head helpers plus `GM_*` garment-surface helpers across elbows,
     wrists/forearms, knees, calves/ankles, shoulders/deltoids, armpits,
     clavicle/upper-chest/trapezius, and hips/pelvis — enabled by default;
     pass `--no-gm-orbits` to opt out):
     driven by hidden non-deform mechanism pivots (`use_deform = False`,
     prefixed `SixNG_`, placed in a hidden `SixNG_Mechanisms` bone collection)
     centered at each anatomical joint pivot doing exact quaternion fractional
     slerp (`LOCAL_OWNER_ORIENT -> LOCAL`, including dedicated clavicle,
     true hip-joint, front-knee, and crease-compressed rear-knee pivots), or
     parented directly to the underlying constrained `RB_*`/`MH_*`/`BM_*`
     body helper (`RB_*_Wrist03`, `MH_*_WristVolumeTop`, `MH_*_Calf`,
     `MH_*_ArmPit`, `BM_*_Trapezius`, `BM_*_Deltoid*`, `MH_*_Knee`,
     `MH_*_Butt`), with rest-offset `SixNG_TGT_*` children copied onto each
     helper via `COPY_TRANSFORMS (REPLACE, WORLD -> WORLD)`.
  3. **Joint-centered `MH_*` helpers** (wrist volume swing on non-twist axes,
     buttock follow, finger knuckles, and 1:1 `MH_*_Toe` follow on `SKEL_*_Toe0`):
     direct quaternion `COPY_ROTATION` without extra mechanism bones.
  4. **Corrective muscle `TRANSFORM` constraints** (credit: `luukholly`, GH #870):
     17 L/R shoulder, torso, hip, and leg corrective recipes (`BM_*_Deltoid*`,
     `BM_*_Pectoralis*`, `BM_*_Scapula`, `BM_*_Trapezius`, `BM_*_Tricep`,
     `MH_*_ArmPit`, `MH_*_Latissimus`, `MH_*_Bicep`, `MH_*_TricepLower`,
     `MH_*_HipFront`, `MH_*_HipSide`, `MH_*_Calf`, `MH_*_KneeCrease`,
     `MH_*_Knee`) using `QUATERNION` input rotation and `MULTIPLY` scale mixing
     (preserving native `Body_Shapes` scales at rest), with analytical sagittal
     L/R mirroring and dynamic per-bone axis remapping across `BLENDER`,
     `TEMPERANCE`, and `FORTUNE` bone orientations.

All constraints and hidden mechanism bones created by this script are prefixed
with `SixNG_` (including `SixNG_Corr_*`) so re-running is 100% idempotent and
`Clear Helper Constraints` cleanly removes all `SixNG_*` constraints, all
`SixNG_*` mechanism bones, and the `SixNG_Mechanisms` bone collection without
touching user constraints or deform bones.

Options:
    <model.glb>       Optional path to a SixNG character GLB. If omitted inside
                      Blender, operates on the active or selected SixNG armature
                      (or any child mesh bound to it).
    --clear           Remove all `SixNG_*` helper constraints and mechanism bones
                      from the target armature instead of applying them.
    --no-roll         Skip `RB_*` roll-bone twist constraints.
    --no-bend         Skip `MH_*` / `GM_*` joint-bend and orbit constraints.
    --gm-orbits       Enable garment helper constraints on `GM_*` bones
                      (enabled by default).
    --no-gm-orbits    Keep `GM_*` garment helpers rigidly parented instead.
    --no-correctives  Skip `SixNG_Corr_*` corrective muscle `TRANSFORM` constraints.
    --correctives     Enable `SixNG_Corr_*` corrective muscle constraints (default).
    --save <path>     Save the resulting Blender scene as a `.blend` file.

Run from Blender's Scripting tab as well: leave `ARGS = []` and press Run Script
to register the `SixNG` 3D View sidebar panel (N -> SixNG -> Helper Constraints),
or set `ARGS` below (e.g. `["--clear"]`).
"""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import math
import os
import re
import sys

# When run from Blender's Scripting tab: leave empty to register the SixNG N-panel,
# or set e.g. ["--no-bend"] / ["--clear"].
ARGS: list[str] = []

CONSTRAINT_PREFIX = "SixNG_"
CORR_PREFIX = "SixNG_Corr_"
MECHANISM_COLLECTION = "SixNG_Mechanisms"
_MAX_BLENDER_NAME = 63

Vec3 = tuple[float, float, float]
Axes3 = tuple[Vec3, Vec3, Vec3]


@dataclass(frozen=True)
class ConstraintSpec:
    """Pure-Python description of one direct native Blender helper constraint.

    `roll_twist` uses a native `TRANSFORM` constraint with quaternion
    `from_rotation_mode = 'SWING_TWIST_{X,Y,Z}'` (zero Euler swing-to-twist bleed);
    `bend_follow` and `bend_swing` use `COPY_ROTATION`.
    """

    bone: str
    target: str
    kind: str  # "roll_twist" | "bend_follow" | "bend_swing"
    influence: float
    invert: bool = False
    axis: str = "X"  # owner longitudinal twist axis ("X" | "Y" | "Z")
    use_owner_orient: bool = False
    category: str = "bend"  # "roll" | "bend"
    name: str = ""
    driver_axis: str = ""  # driver longitudinal twist axis (defaults to `axis`)


@dataclass(frozen=True)
class PivotSpec:
    """Pure-Python description of one hidden joint-center half-angle pivot bone."""

    name: str  # e.g. "SixNG_PIVOT_L_Knee"
    parent: str  # proximal bone (e.g. "RB_L_Thigh03" or "SKEL_L_Thigh")
    pivot_bone: str  # joint-center bone (e.g. "SKEL_L_Calf")
    driver: str  # driving bone (e.g. "SKEL_L_Calf")
    influence: float = 0.50


@dataclass(frozen=True)
class OrbitSpec:
    """Pure-Python description of one surface-offset helper orbiting a joint pivot or body helper."""

    bone: str  # e.g. "GM_L01_L_Knee_CF"
    pivot_name: str  # e.g. "SixNG_PIVOT_L_Knee" or existing helper "RB_L_Wrist03"
    target_name: str  # e.g. "SixNG_TGT_GM_L01_L_Knee_CF"
    driver: str  # e.g. "SKEL_L_Calf"
    constraint_name: str = f"{CONSTRAINT_PREFIX}Orbit_Half"
    inherit_scale: str = "FULL"  # "FULL" or "NONE" (prevents shrink-scale pinch on hip/trap GM_*)


@dataclass(frozen=True)
class CorrectiveTransformSpec:
    """Pure-Python description of one native Blender `TRANSFORM` corrective constraint.

    Always satisfies `from_min_rad <= from_max_rad` and maps a single driver
    quaternion rotation axis (`from_axis`) onto 1-3 owner channels (`outputs`)
    of type `ROTATION` (radians), `LOCATION` (meters), or `SCALE` (multipliers).
    """

    bone: str
    target: str
    map_to: str  # "ROTATION" | "LOCATION" | "SCALE"
    from_axis: str  # actual driver local axis ("X" | "Y" | "Z")
    from_min_rad: float
    from_max_rad: float
    outputs: tuple[tuple[str, float, float], ...]  # (owner_axis, to_min, to_max)
    name: str
    influence: float = 1.0


@dataclass(frozen=True)
class HelperRigPlan:
    """Complete pure-Python plan of direct constraints, orbit pivots, and correctives."""

    constraints: tuple[ConstraintSpec, ...]
    pivots: tuple[PivotSpec, ...]
    orbits: tuple[OrbitSpec, ...]
    correctives: tuple[CorrectiveTransformSpec, ...] = ()


@dataclass(frozen=True)
class _CorrectiveRecipe:
    """Canonical Left-side anatomical recipe for one corrective `TRANSFORM` channel group.

    Directions use pure anatomical semantics (no hardcoded retail floats):
    - Driver input `from_dir`: `"along"` (driver X_bl), `"flex"` (driver Y_bl), `"back"` (driver Z_bl).
    - Owner output `to_dir` per channel: `"along"`, `"flex"`, `"back"` (relative to driver's
      anatomical frame), `"w_out"` (+X left), `"w_back"` (+Y posterior), `"w_up"` (+Z superior),
      or `"uniform"` (all 3 scale axes identically).
    - `to_values`: `(val_at_from_min, val_at_from_max)` in degrees (ROTATION), meters (LOCATION),
      or scale factors (SCALE).
    - `canon_axis`: canonical `BLENDER` Left-side local axis (`"X"|"Y"|"Z"`) + sign (`+1|-1`)
      used as a clean fallback when bone geometry is omitted in hierarchy-only tests.
    """

    bone_left: str
    driver_left: str
    map_to: str  # "ROTATION" | "LOCATION" | "SCALE"
    from_dir: str  # "along" | "flex" | "back"
    from_deg: tuple[float, float]
    # Each output entry: (anatomical_dir, sign_in_anatomical_dir, canon_bl_axis, val_at_min, val_at_max)
    channels: tuple[tuple[str, int, str, float, float], ...]


# Bones whose orbit pivot is superseded by `SixNG_Corr_*` TRANSFORM constraints when
# `enable_correctives=True` (so zero orphaned `SixNG_TGT_*` mechanism bones are created).
_CORRECTIVE_SUPERSEDED_ORBITS: frozenset[str] = frozenset(
    {"MH_L_Knee", "MH_R_Knee", "MH_L_KneeCrease", "MH_R_KneeCrease"}
)

# 17 L/R corrective muscle recipes adapted from `luukholly`'s GH #870 contribution:
# - Clean readable Python (zero b85 blobs, zero network calls).
# - Scale recipes use `MULTIPLY` mixing and safe minimum clamps (>= 0.35) preserving
#   exact anatomical slopes without collapsing to near-singular 0.01 scales at extremes.
# - Automatically mirrored to `_R_` via sagittal vector/pseudovector math and remapped
#   dynamically across `BLENDER`, `TEMPERANCE`, `FORTUNE`, and custom bone orientations.
CORRECTIVE_MUSCLE_RECIPES: tuple[_CorrectiveRecipe, ...] = (
    # --- Shoulders / Deltoids / Torso ---
    _CorrectiveRecipe(
        "BM_L_DeltoidBack",
        "SKEL_L_UpperArm",
        "ROTATION",
        "flex",
        (-180.0, 0.0),
        (("flex", +1, "Z", -160.0, 0.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_DeltoidBack",
        "SKEL_L_UpperArm",
        "ROTATION",
        "flex",
        (0.0, 180.0),
        (("flex", +1, "Z", 0.0, 99.2),),
    ),
    _CorrectiveRecipe(
        "BM_L_DeltoidBack",
        "SKEL_L_UpperArm",
        "ROTATION",
        "flex",
        (-180.0, 180.0),
        (("flex", +1, "Z", -90.0, 90.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_DeltoidBack",
        "SKEL_L_UpperArm",
        "ROTATION",
        "back",
        (-90.0, 0.0),
        (("back", -1, "Y", 90.0, 0.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_DeltoidBack",
        "SKEL_L_UpperArm",
        "LOCATION",
        "flex",
        (0.0, 180.0),
        (("along", +1, "X", 0.0, 0.20),),
    ),
    _CorrectiveRecipe(
        "BM_L_DeltoidFront",
        "SKEL_L_UpperArm",
        "ROTATION",
        "flex",
        (0.0, 180.0),
        (("flex", +1, "Z", 0.0, 180.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_DeltoidFront",
        "SKEL_L_UpperArm",
        "LOCATION",
        "flex",
        (-180.0, 0.0),
        (("w_back", -1, "Y", -0.20, 0.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_DeltoidMid",
        "SKEL_L_UpperArm",
        "ROTATION",
        "flex",
        (-180.0, 180.0),
        (("flex", +1, "Z", -90.0, 90.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_DeltoidMid",
        "SKEL_L_UpperArm",
        "ROTATION",
        "back",
        (-90.0, 0.0),
        (("back", -1, "Y", 90.0, 0.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_PectoralisLo",
        "SKEL_L_Clavicle",
        "ROTATION",
        "back",
        (-90.0, 0.0),
        (("back", -1, "Y", 45.0, 0.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_PectoralisLo",
        "SKEL_L_UpperArm",
        "SCALE",
        "flex",
        (0.0, 120.0),
        (("uniform", +1, "X", 1.0, 0.40),),
    ),
    _CorrectiveRecipe(
        "BM_L_Pectoralis",
        "SKEL_L_Clavicle",
        "ROTATION",
        "back",
        (-90.0, 0.0),
        (("back", -1, "Y", 90.0, 0.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_Scapula",
        "SKEL_L_UpperArm",
        "LOCATION",
        "flex",
        (-180.0, 0.0),
        (("w_out", -1, "X", 0.10, 0.0), ("w_up", -1, "Z", -0.10, 0.0)),
    ),
    _CorrectiveRecipe(
        "BM_L_Scapula",
        "SKEL_L_Clavicle",
        "LOCATION",
        "flex",
        (-180.0, 0.0),
        (("w_out", -1, "X", 0.10, 0.0), ("w_up", -1, "Z", 0.10, 0.0)),
    ),
    _CorrectiveRecipe(
        "BM_L_Trapezius",
        "SKEL_L_Clavicle",
        "ROTATION",
        "back",
        (-90.0, 0.0),
        (("w_back", +1, "Y", 90.0, 0.0),),
    ),
    _CorrectiveRecipe(
        "BM_L_Trapezius",
        "SKEL_L_Clavicle",
        "SCALE",
        "back",
        (-50.0, 0.0),
        (("uniform", +1, "X", 0.45, 1.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_ArmPit",
        "SKEL_L_Clavicle",
        "LOCATION",
        "back",
        (-180.0, 0.0),
        (("w_up", -1, "Y", -0.05, 0.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_ArmPit",
        "SKEL_L_UpperArm",
        "LOCATION",
        "back",
        (-180.0, 0.0),
        (("w_up", -1, "Y", -0.05, 0.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_Latissimus",
        "SKEL_L_Clavicle",
        "ROTATION",
        "back",
        (-180.0, 0.0),
        (("w_back", -1, "Y", 180.0, 0.0),),
    ),
    # --- Arms (Bicep / Tricep) ---
    _CorrectiveRecipe(
        "BM_L_Tricep",
        "SKEL_L_Forearm",
        "SCALE",
        "flex",
        (-90.0, 0.0),
        (("along", +1, "X", 3.0, 1.0), ("flex", +1, "Y", 2.0, 1.0), ("w_back", +1, "Z", 3.0, 1.0)),
    ),
    _CorrectiveRecipe(
        "BM_L_Tricep",
        "SKEL_L_Forearm",
        "LOCATION",
        "flex",
        (0.0, 90.0),
        (("along", +1, "X", 0.0, 0.05),),
    ),
    _CorrectiveRecipe(
        "MH_L_Bicep",
        "SKEL_L_Forearm",
        "ROTATION",
        "flex",
        (0.0, 180.0),
        (("flex", +1, "Y", 0.0, 25.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_Bicep",
        "SKEL_L_Forearm",
        "SCALE",
        "flex",
        (-90.0, 0.0),
        (("uniform", +1, "X", 0.50, 1.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_TricepLower",
        "SKEL_L_Forearm",
        "SCALE",
        "flex",
        (-90.0, 0.0),
        (("flex", +1, "Y", 1.5, 1.0), ("along", -1, "Z", 2.0, 1.0), ("other", +1, "X", 2.0, 1.0)),
    ),
    _CorrectiveRecipe(
        "MH_L_TricepLower",
        "SKEL_L_Forearm",
        "LOCATION",
        "flex",
        (0.0, 90.0),
        (("along", -1, "Z", 0.0, -0.05),),
    ),
    # --- Hips / Legs / Knees ---
    _CorrectiveRecipe(
        "MH_L_HipFront",
        "SKEL_L_Thigh",
        "ROTATION",
        "flex",
        (0.0, 180.0),
        (("w_out", -1, "Y", 0.0, 90.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_HipFront",
        "SKEL_L_Thigh",
        "SCALE",
        "flex",
        (0.0, 120.0),
        (("uniform", +1, "X", 1.0, 0.40),),
    ),
    _CorrectiveRecipe(
        "MH_L_HipSide",
        "SKEL_L_Thigh",
        "ROTATION",
        "back",
        (-180.0, 0.0),
        (("w_back", -1, "Y", 90.0, 0.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_HipSide",
        "SKEL_L_Thigh",
        "SCALE",
        "back",
        (-120.0, 0.0),
        (("uniform", +1, "X", 0.40, 1.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_Calf",
        "SKEL_L_Calf",
        "SCALE",
        "flex",
        (-134.8, -90.0),
        (("flex", +1, "Y", 1.4, 1.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_Calf",
        "SKEL_L_Calf",
        "ROTATION",
        "flex",
        (-134.8, -90.0),
        (("flex", +1, "Y", -16.8, 0.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_KneeCrease",
        "SKEL_L_Calf",
        "SCALE",
        "flex",
        (-130.0, 0.0),
        (("uniform", +1, "X", 0.35, 1.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_Knee",
        "SKEL_L_Calf",
        "ROTATION",
        "flex",
        (-180.0, 0.0),
        (("flex", +1, "Y", 100.0, 0.0),),
    ),
    _CorrectiveRecipe(
        "MH_L_Knee",
        "SKEL_L_Calf",
        "LOCATION",
        "flex",
        (-180.0, 0.0),
        (("along", +1, "X", -0.002, 0.0), ("back", +1, "Z", 0.01, 0.0)),
    ),
)


_FINGER_RE = re.compile(r"^MH_([LR])_Finger([0-4])([012])(.*)$")
_GM_SIDE_RE = re.compile(r"^GM_[A-Za-z0-9]+_([LR])_(.+)$")
_GM_CENTER_PELVIS_RE = re.compile(r"^GM_[A-Za-z0-9]+_C_Pelvis_([LR])(F|B)?$")
_GM_CENTER_UPPER_SPINE_RE = re.compile(r"^GM_[A-Za-z0-9]+_C_(Spine[45])_([LR])(F|B)$")


def strip_duplicate_suffix(name: str) -> str:
    """Strip merged-part `.N` suffixes (e.g. `GM_U01_L_Elbow_CB.3` -> `GM_U01_L_Elbow_CB`)."""
    head, sep, tail = name.partition(".")
    if sep and tail.isdigit():
        return head
    return name


def make_mechanism_target_name(bone_name: str) -> str:
    """Return a deterministic `SixNG_TGT_*` name guaranteed <= 63 UTF-8 bytes."""
    candidate = f"{CONSTRAINT_PREFIX}TGT_{bone_name}"
    if len(candidate.encode("utf-8")) <= _MAX_BLENDER_NAME:
        return candidate
    digest = hashlib.sha1(bone_name.encode("utf-8")).hexdigest()[:8]
    prefix = f"{CONSTRAINT_PREFIX}TGT_"
    keep = _MAX_BLENDER_NAME - len(prefix) - 1 - len(digest)
    return f"{prefix}{bone_name[:keep]}_{digest}"


def parse_args(argv: list[str]) -> dict:
    """Parse CLI arguments after `--` (or ARGS in the Scripting tab)."""
    opts: dict = {
        "model": None,
        "clear": False,
        "enable_roll": True,
        "enable_bend": True,
        "enable_gm_orbits": True,
        "enable_correctives": True,
        "save": None,
    }
    it = iter(argv)
    for arg in it:
        if arg == "--clear":
            opts["clear"] = True
        elif arg == "--no-roll":
            opts["enable_roll"] = False
        elif arg == "--no-bend":
            opts["enable_bend"] = False
        elif arg == "--gm-orbits":
            opts["enable_gm_orbits"] = True
        elif arg == "--no-gm-orbits":
            opts["enable_gm_orbits"] = False
        elif arg == "--no-correctives":
            opts["enable_correctives"] = False
        elif arg == "--correctives":
            opts["enable_correctives"] = True
        elif arg == "--save":
            try:
                opts["save"] = next(it)
            except StopIteration:
                raise SystemExit("--save requires a file path")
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


def _dot3(a: Vec3, b: Vec3) -> float:
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def _sub3(a: Vec3, b: Vec3) -> Vec3:
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def _norm3(v: Vec3) -> Vec3 | None:
    l2 = _dot3(v, v)
    if l2 <= 1e-12:
        return None
    inv = 1.0 / math.sqrt(l2)
    return (v[0] * inv, v[1] * inv, v[2] * inv)


def _cross3(a: Vec3, b: Vec3) -> Vec3:
    return (
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    )


def mirror_sagittal_vec(v: Vec3) -> Vec3:
    """Sagittal reflection (`X -> -X`) for polar vectors (positions/translations)."""
    return (-v[0], v[1], v[2])


def mirror_sagittal_rot_axis(v: Vec3) -> Vec3:
    """Sagittal reflection (`X -> -X`, `det = -1`) for axial rotation pseudovectors."""
    return (v[0], -v[1], -v[2])


def detect_twist_axis(
    axes_xyz: Axes3,
    limb_dir: Vec3,
    default_axis: str = "X",
) -> tuple[str, int]:
    """Return `(axis_name, sign)` of the local bone axis best aligned with `limb_dir`.

    Automatically distinguishes raw glTF/RAGE bones (`+X` along limb) from
    re-oriented Blender bones (`TEMPERANCE` / `FORTUNE` / manual `+Y` along limb)
    and flipped bones (`sign = -1`).
    """
    d = _norm3(limb_dir)
    if d is None:
        return (default_axis, 1)

    best_axis = default_axis
    best_dot = 0.0
    for ax_name, ax_vec in zip(("X", "Y", "Z"), axes_xyz):
        ax_n = _norm3(ax_vec)
        if ax_n is None:
            continue
        dp = _dot3(ax_n, d)
        if abs(dp) > abs(best_dot):
            best_dot = dp
            best_axis = ax_name
    return (best_axis, 1 if best_dot >= 0.0 else -1)


def twist_euler_order(axis: str) -> str:
    """Return a gimbal-safe Euler order with `axis` innermost (twist) and flexion outermost."""
    if axis == "Y":
        return "YXZ"
    if axis == "Z":
        return "ZYX"
    return "XZY"


def resolve_limb_direction(
    driver: str,
    bone_heads: dict[str, Vec3] | None,
) -> Vec3 | None:
    """Compute anatomical longitudinal vector for `driver` from rest-pose joint heads."""
    if not bone_heads:
        return None

    for side in ("L", "R"):
        if driver == f"SKEL_{side}_Hand":
            a = bone_heads.get(f"SKEL_{side}_Forearm")
            b = bone_heads.get(f"SKEL_{side}_Hand")
            if a is not None and b is not None:
                return _norm3(_sub3(b, a))
        elif driver == f"SKEL_{side}_Clavicle":
            a = bone_heads.get(f"SKEL_{side}_Clavicle")
            b = bone_heads.get(f"SKEL_{side}_UpperArm")
            if a is not None and b is not None:
                return _norm3(_sub3(b, a))
        elif driver == f"SKEL_{side}_UpperArm":
            a = bone_heads.get(f"SKEL_{side}_UpperArm")
            b = bone_heads.get(f"SKEL_{side}_Forearm")
            if a is not None and b is not None:
                return _norm3(_sub3(b, a))
        elif driver == f"SKEL_{side}_Forearm":
            a = bone_heads.get(f"SKEL_{side}_Forearm")
            b = bone_heads.get(f"SKEL_{side}_Hand")
            if a is not None and b is not None:
                return _norm3(_sub3(b, a))
        elif driver == f"SKEL_{side}_Thigh":
            a = bone_heads.get(f"SKEL_{side}_Thigh")
            b = bone_heads.get(f"SKEL_{side}_Calf")
            if a is not None and b is not None:
                return _norm3(_sub3(b, a))
        elif driver == f"SKEL_{side}_Calf":
            a = bone_heads.get(f"SKEL_{side}_Calf")
            b = bone_heads.get(f"SKEL_{side}_Foot")
            if a is not None and b is not None:
                return _norm3(_sub3(b, a))

    if driver == "SKEL_Head":
        a = bone_heads.get("SKEL_Neck0")
        b = bone_heads.get("SKEL_Head")
        if a is not None and b is not None:
            return _norm3(_sub3(b, a))
    return None


def compute_driver_anatomical_frame(
    driver_left: str,
    bone_heads: dict[str, Vec3] | None,
) -> dict[str, Vec3] | None:
    """Build pure analytical `(along, flex, back)` unit vectors for a Left-side driver.

    In Blender Z-up (`+X` = Left, `+Y` = Back, `+Z` = Up), all 5 RAGE limb/clavicle
    drivers (`UpperArm`, `Clavicle`, `Forearm`, `Thigh`, `Calf`) have:
    - `along`: normalized vector from joint head to child joint head (`X_bl`),
    - `back`: world posterior `+Y` orthogonalized against `along` (`Z_bl`),
    - `flex`: `back x along` (sagittal flexion hinge axis, `Y_bl`).
    """
    along = resolve_limb_direction(driver_left, bone_heads)
    if along is None:
        return None
    world_back: Vec3 = (0.0, 1.0, 0.0)
    d = _dot3(world_back, along)
    back_orth = (world_back[0] - along[0] * d, world_back[1] - along[1] * d, world_back[2] - along[2] * d)
    back = _norm3(back_orth)
    if back is None:
        back = (0.0, 0.0, 1.0)
    flex = _norm3(_cross3(back, along))
    if flex is None:
        return None
    return {"along": along, "flex": flex, "back": back}


def _anatomical_dir_vector(
    dir_key: str,
    driver_frame_l: dict[str, Vec3] | None,
) -> Vec3 | None:
    if dir_key == "w_out":
        return (1.0, 0.0, 0.0)
    if dir_key == "w_back":
        return (0.0, 1.0, 0.0)
    if dir_key == "w_up":
        return (0.0, 0.0, 1.0)
    if driver_frame_l is not None and dir_key in driver_frame_l:
        return driver_frame_l[dir_key]
    return None


def _canon_axis_for_driver_dir(from_dir: str) -> str:
    return {"along": "X", "flex": "Y", "back": "Z"}[from_dir]


def _canon_mirror_sign(axis: str, kind: str) -> int:
    """Universal RAGE L->R mirror sign on canonical BLENDER axes (verified 1.00 across all 22 bones)."""
    if kind == "ROTATION":
        return 1 if axis == "Y" else -1  # X -> -X, Y -> +Y, Z -> -Z
    if kind == "LOCATION":
        return -1 if axis == "Y" else 1  # X -> +X, Y -> -Y, Z -> +Z
    return 1  # SCALE never flips sign


def _remap_range_for_signs(
    from_min: float,
    from_max: float,
    to_min: float,
    to_max: float,
    s_in: int,
    s_out: int,
    *,
    is_scale: bool = False,
) -> tuple[float, float, float, float]:
    """Apply input/output sign flips `(s_in, s_out)` keeping `from_min <= from_max`."""
    out_a = to_min if is_scale else (s_out * to_min)
    out_b = to_max if is_scale else (s_out * to_max)
    if s_in >= 0:
        return (from_min, from_max, out_a, out_b)
    # Negating the input interval reverses endpoint order: swap both pairs so from_min <= from_max!
    return (-from_max, -from_min, out_b, out_a)


def _is_ancestor(
    maybe_ancestor: str,
    bone: str,
    bone_parents: dict[str, str | None],
) -> bool:
    """Return True if `maybe_ancestor` is strictly above `bone` in `bone_parents`."""
    cur = bone_parents.get(bone)
    steps = 0
    limit = len(bone_parents) + 1
    while cur is not None and steps < limit:
        if cur == maybe_ancestor:
            return True
        cur = bone_parents.get(cur)
        steps += 1
    return False


def _match_rb_roll_spec(base: str) -> tuple[str, float, bool] | None:
    """Return `(driver_bone, influence, invert_twist)` for an `RB_*` roll bone, or None."""
    if not base.startswith("RB_"):
        return None
    if base == "RB_Neck_1":
        return ("SKEL_Head", 0.50, False)

    for side in ("L", "R"):
        prefix = f"RB_{side}_"
        if not base.startswith(prefix):
            continue
        tail = base[len(prefix) :]
        wrist_weights = {
            "Wrist01": 0.75,
            "Wrist02": 0.50,
            "Wrist03": 0.25,
            "ForeArmRoll": 0.50,
        }
        if tail in wrist_weights:
            return (f"SKEL_{side}_Hand", wrist_weights[tail], False)

        shoulder_weights = {
            "Shoulder01": 0.75,
            "Shoulder02": 0.50,
            "Shoulder03": 0.25,
            "ArmRoll": 0.50,
        }
        if tail in shoulder_weights:
            return (f"SKEL_{side}_UpperArm", shoulder_weights[tail], True)

        thigh_weights = {
            "Hip": 0.75,
            "Thigh01": 0.75,
            "Thigh02": 0.50,
            "ThighRoll": 0.35,
            "Thigh03": 0.25,
        }
        if tail in thigh_weights:
            return (f"SKEL_{side}_Thigh", thigh_weights[tail], True)
    return None


def _match_gm_helper_follow(
    base: str,
    bone_name: str,
    bone_parents: dict[str, str | None],
    *,
    corrective_bones: set[str] | frozenset[str] = frozenset(),
) -> tuple[str, str, str, str] | None:
    """Return `(helper_bone, driver, constraint_name, inherit_scale)` for a `GM_*` bone
    that should track an existing constrained `RB_*`/`MH_*`/`BM_*` body helper via a
    rest-offset `SixNG_TGT_*` child.

    Never double-constrains `GM_*` bones already natively parented to an `RB_*` roll bone
    (e.g. `GM_*_Thigh01_*` on `RB_*_Thigh01`, `GM_*_UpperArm01_*` on `RB_*_Shoulder01`).
    """
    if not base.startswith("GM_") or base.startswith("GM_CULL_"):
        return None
    cur_parent = bone_parents.get(bone_name)
    if cur_parent is not None and cur_parent.startswith("RB_"):
        # Allow `GM_*_Knee_*` (which some garments parent to `RB_*_Thigh03` instead of
        # `SKEL_*_Calf`) to track patella/knee helpers cleanly.
        m_rb_side = _GM_SIDE_RE.match(base)
        if not (m_rb_side and m_rb_side.group(2).startswith("Knee")):
            return None

    def _pick(cands: tuple[str, ...]) -> str | None:
        for h in cands:
            if (
                h in bone_parents
                and h != bone_name
                and h != cur_parent
                and not _is_ancestor(bone_name, h, bone_parents)
            ):
                return h
        return None

    # Rear buttock pelvis ring (`GM_*_C_Pelvis_{LB,RB}`): track `MH_*_Butt` (which sits
    # right at the hip joint center `SKEL_*_Thigh` with 40% bend_follow). Lateral & anterior
    # pelvis (`_L`, `_R`, `_LF`, `_RF`) fall through to the true hip-joint pivot
    # `SixNG_PIVOT_{L,R}_Hip` instead of the waist-height `MH_*_HipFront`/`HipSide` bones
    # (which sit 12-18 cm above the hip joint and cause large lever-arm fling on hip flexion).
    m_pelvis = _GM_CENTER_PELVIS_RE.match(base)
    if m_pelvis:
        side, dir_tag = m_pelvis.group(1), m_pelvis.group(2)
        if dir_tag == "B":
            h = _pick((f"MH_{side}_Butt",))
            if h is not None:
                return (h, f"SKEL_{side}_Thigh", f"{CONSTRAINT_PREFIX}GM_HipFollow", "FULL")
        return None

    m_side = _GM_SIDE_RE.match(base)
    if not m_side:
        return None
    side, rest = m_side.group(1), m_side.group(2)

    # Front kneecap garment helper -> underlying patella corrective `MH_*_Knee` when active;
    # falls through to patella-matched `SixNG_PIVOT_*_KneeFront` otherwise.
    if rest == "Knee_CF":
        patella = f"MH_{side}_Knee"
        if patella in corrective_bones:
            h = _pick((patella,))
            if h is not None:
                return (h, f"SKEL_{side}_Calf", f"{CONSTRAINT_PREFIX}GM_KneeFrontFollow", "FULL")
        return None

    # Shoulder deltoid cap helpers -> matching active `BM_*_Deltoid{Mid,Front,Back}` corrective
    # muscles so sleeves/shoulders deform in lockstep with the underlying deltoid silhouette;
    # falls through to `SixNG_PIVOT_*_Shoulder` when correctives are disabled or BM_* is absent.
    if rest.startswith("Delt"):
        delt_map = {
            "Delt_O": f"BM_{side}_DeltoidMid",
            "Delt_F": f"BM_{side}_DeltoidFront",
            "Delt_B": f"BM_{side}_DeltoidBack",
        }
        cand = delt_map.get(rest)
        if cand is not None and cand in corrective_bones:
            h = _pick((cand,))
            if h is not None:
                return (h, f"SKEL_{side}_UpperArm", f"{CONSTRAINT_PREFIX}GM_DeltFollow", "FULL")
        return None

    # Mid-forearm sleeve ring -> proximal/mid forearm roll bone (`RB_*_Wrist03`/`Wrist02`)
    if rest.startswith("Forearm01"):
        h = _pick((f"RB_{side}_Wrist03", f"RB_{side}_Wrist02"))
        if h is not None:
            return (h, f"SKEL_{side}_Hand", f"{CONSTRAINT_PREFIX}GM_RollFollow", "FULL")
        return None

    # Distal wrist cuff -> `MH_*_WristVolume*` (75% twist + 50% hand bend, zero double-twist)
    # or `RB_*_Wrist01` roll bone; falls through to `SixNG_PIVOT_*_Wrist` if absent.
    if rest.startswith(("Forearm02", "Wrist")):
        h = _pick((f"MH_{side}_WristVolumeTop", f"MH_{side}_WristVolumeBottom", f"RB_{side}_Wrist01"))
        if h is not None:
            return (h, f"SKEL_{side}_Hand", f"{CONSTRAINT_PREFIX}GM_WristFollow", "FULL")
        return None

    # Posterior mid-calf pant ring -> `MH_*_Calf` (bulges during deep knee flexion)
    if rest == "Calf01_CB":
        h = _pick((f"MH_{side}_Calf",))
        if h is not None:
            return (h, f"SKEL_{side}_Calf", f"{CONSTRAINT_PREFIX}GM_CalfFollow", "FULL")
        return None

    # Armpit gusset -> `MH_*_ArmPit` corrective
    if rest.startswith("Armpit"):
        h = _pick((f"MH_{side}_ArmPit",))
        if h is not None:
            return (h, f"SKEL_{side}_UpperArm", f"{CONSTRAINT_PREFIX}GM_ArmpitFollow", "FULL")
        return None

    # Lateral neck/shoulder trapezius -> `BM_*_Trapezius` corrective when active (NONE
    # inherit_scale avoids shrink pinch while matching the full clavicular lift of the
    # trapezius ridge); falls through to `SixNG_PIVOT_*_Clavicle` when absent or disabled.
    if rest.startswith("Trap"):
        trap = f"BM_{side}_Trapezius"
        if trap in corrective_bones:
            h = _pick((trap,))
            if h is not None:
                return (h, f"SKEL_{side}_Clavicle", f"{CONSTRAINT_PREFIX}GM_TrapFollow", "NONE")
        return None

    return None


def _match_orbit_joint(base: str, *, include_gm: bool = True) -> tuple[str, str] | None:
    """Return `(side, joint_kind)` for surface-offset body and garment helpers."""
    if base.startswith("GM_CULL_"):
        return None

    if base.startswith("GM_"):
        if not include_gm:
            return None
        # Lateral/anterior/rear pelvis ring -> true hip-joint pivots (`SixNG_PIVOT_{L,R}_Hip*`)
        m_pelvis = _GM_CENTER_PELVIS_RE.match(base)
        if m_pelvis:
            side, dir_tag = m_pelvis.group(1), m_pelvis.group(2)
            return (side, "HipFront" if dir_tag == "F" else "Hip")
        # Upper-chest/clavicle/scapula ring (`GM_*_C_Spine5_{LF,RF,LB,RB}`,
        # `GM_Hood_C_Spine5_{LB,RB}`, `GM_*_C_Spine4_{LF,RF,LB,RB}`) -> clavicle pivots
        m_usp = _GM_CENTER_UPPER_SPINE_RE.match(base)
        if m_usp:
            spine_lvl, side = m_usp.group(1), m_usp.group(2)
            return (side, "Clavicle" if spine_lvl == "Spine5" else "ClavicleLower")
        m_side = _GM_SIDE_RE.match(base)
        if not m_side:
            return None
        side, rest = m_side.group(1), m_side.group(2)
        if rest.startswith("Trap"):
            return (side, "Clavicle")
        if rest.startswith("Elbow"):
            return (side, "Elbow")
        if rest == "Knee_CF":
            return (side, "KneeFront")
        if rest == "Knee_CB":
            return (side, "KneeBack")
        if rest.startswith("Knee"):
            return (side, "Knee")
        if rest.startswith("Delt"):
            return (side, "Shoulder")
        if rest.startswith(("Calf02", "Ankle")):
            return (side, "Ankle")
        if rest.startswith(("Forearm02", "Wrist")):
            return (side, "Wrist")
        return None

    if base.startswith("MH_"):
        for side in ("L", "R"):
            prefix = f"MH_{side}_"
            if not base.startswith(prefix):
                continue
            tail = base[len(prefix) :]
            if tail in ("Elbow", "ElbowUpper", "ElbowCrease", "ElbowLower", "OuterElbow", "InnerElbow"):
                return (side, "Elbow")
            if tail in ("Knee", "KneeRear", "KneeCrease"):
                return (side, "Knee")
            if tail == "HumerusHead":
                return (side, "Shoulder")
    return None


def _pivot_def_for_joint(
    side: str,
    joint_kind: str,
    bone_parents: dict[str, str | None],
) -> PivotSpec | None:
    """Build a cycle-free `PivotSpec` for `(side, joint_kind)` if required SKEL bones exist."""
    influence = 0.50
    if joint_kind == "Elbow":
        driver = f"SKEL_{side}_Forearm"
        preferred_parents = (f"RB_{side}_Shoulder03", f"SKEL_{side}_UpperArm")
    elif joint_kind == "Knee":
        driver = f"SKEL_{side}_Calf"
        preferred_parents = (f"RB_{side}_Thigh03", f"SKEL_{side}_Thigh")
    elif joint_kind == "KneeFront":
        driver = f"SKEL_{side}_Calf"
        preferred_parents = (f"RB_{side}_Thigh03", f"SKEL_{side}_Thigh")
        influence = 0.40
    elif joint_kind == "KneeBack":
        driver = f"SKEL_{side}_Calf"
        preferred_parents = (f"RB_{side}_Thigh03", f"SKEL_{side}_Thigh")
        influence = 0.50
    elif joint_kind == "Shoulder":
        driver = f"SKEL_{side}_UpperArm"
        preferred_parents = (f"SKEL_{side}_Clavicle",)
    elif joint_kind == "Clavicle":
        driver = f"SKEL_{side}_Clavicle"
        preferred_parents = ("SKEL_Spine5", "SKEL_Spine4")
        influence = 0.85
    elif joint_kind == "ClavicleLower":
        driver = f"SKEL_{side}_Clavicle"
        preferred_parents = ("SKEL_Spine4", "SKEL_Spine5")
        influence = 0.60
    elif joint_kind == "Hip":
        driver = f"SKEL_{side}_Thigh"
        preferred_parents = ("SKEL_Pelvis",)
        influence = 0.35
    elif joint_kind == "HipFront":
        driver = f"SKEL_{side}_Thigh"
        preferred_parents = ("SKEL_Pelvis",)
        influence = 0.30
    elif joint_kind == "Wrist":
        driver = f"SKEL_{side}_Hand"
        preferred_parents = (f"SKEL_{side}_Forearm",)
        influence = 0.65
    elif joint_kind == "Ankle":
        driver = f"SKEL_{side}_Foot"
        preferred_parents = (f"SKEL_{side}_Calf",)
    else:
        return None

    if driver not in bone_parents:
        return None

    parent = None
    for cand in preferred_parents:
        if cand in bone_parents and cand != driver and not _is_ancestor(driver, cand, bone_parents):
            parent = cand
            break
    if parent is None:
        return None

    return PivotSpec(
        name=f"{CONSTRAINT_PREFIX}PIVOT_{side}_{joint_kind}",
        parent=parent,
        pivot_bone=driver,
        driver=driver,
        influence=influence,
    )


def _match_direct_bend(
    base: str,
    bone_name: str,
    bone_parents: dict[str, str | None],
) -> tuple[str, float, str] | None:
    """Return `(driver_bone, influence, kind)` for joint-centered `MH_*` helpers."""
    if not base.startswith("MH_"):
        return None

    m_finger = _FINGER_RE.match(base)
    if m_finger:
        side, digit, seg, suffix = m_finger.group(1), m_finger.group(2), m_finger.group(3), m_finger.group(4)
        if digit == "0" and seg == "0" and suffix == "":
            return (f"SKEL_{side}_Finger00", 0.50, "bend_follow")
        if digit == "0" and seg == "1" and suffix in ("Bulge", "Top"):
            if suffix == "Bulge":
                return (f"SKEL_{side}_Finger01", 0.50, "bend_follow")
            return (f"SKEL_{side}_Finger00", 0.50, "bend_follow")
        if seg == "0" and suffix in ("Bulge", "Top", "Stretch"):
            return (f"SKEL_{side}_Finger{digit}1", 0.50, "bend_follow")
        if seg == "1" and suffix == "":
            return (f"SKEL_{side}_Finger{digit}2", 0.50, "bend_follow")
        return None

    for side in ("L", "R"):
        prefix = f"MH_{side}_"
        if not base.startswith(prefix):
            continue
        tail = base[len(prefix) :]

        if tail == "Butt":
            return (f"SKEL_{side}_Thigh", 0.40, "bend_follow")

        if tail.startswith("WristVolume"):
            if bone_parents.get(bone_name) == f"RB_{side}_Wrist01":
                return (f"SKEL_{side}_Hand", 0.50, "bend_swing")
            return (f"SKEL_{side}_Hand", 0.50, "bend_follow")
        if tail == "Wrist":
            return (f"SKEL_{side}_Hand", 0.50, "bend_follow")

        if tail == "Toe":
            return (f"SKEL_{side}_Toe0", 1.00, "bend_follow")

    return None


def _resolve_twist_axis_for_pair(
    owner: str,
    driver: str,
    bone_heads: dict[str, Vec3] | None,
    bone_axes: dict[str, Axes3] | None,
) -> tuple[str, str, bool, bool]:
    """Return `(owner_axis, driver_axis, flip_sign, use_owner_orient)` for a twist/swing pair."""
    limb_dir = resolve_limb_direction(driver, bone_heads)
    if limb_dir is None or not bone_axes:
        return ("X", "X", False, False)

    drv_axes = bone_axes.get(driver)
    own_axes = bone_axes.get(owner)
    if drv_axes is None and own_axes is None:
        return ("X", "X", False, False)

    drv_axis, drv_sign = detect_twist_axis(drv_axes, limb_dir) if drv_axes is not None else ("X", 1)
    own_axis, own_sign = detect_twist_axis(own_axes, limb_dir) if own_axes is not None else (drv_axis, drv_sign)

    return (own_axis, drv_axis, drv_sign != own_sign, drv_axis != own_axis)


def _plan_corrective_muscles(
    bone_parents: dict[str, str | None],
    bone_heads: dict[str, Vec3] | None,
    bone_axes: dict[str, Axes3] | None,
) -> list[CorrectiveTransformSpec]:
    """Build mirrored, axis-adaptive `SixNG_Corr_*` TRANSFORM constraints for L & R sides."""
    specs: list[CorrectiveTransformSpec] = []
    per_bone_idx: dict[str, int] = {}
    driver_frames_l: dict[str, dict[str, Vec3] | None] = {}

    for recipe in CORRECTIVE_MUSCLE_RECIPES:
        if recipe.driver_left not in driver_frames_l:
            driver_frames_l[recipe.driver_left] = compute_driver_anatomical_frame(
                recipe.driver_left, bone_heads
            )
        drv_frame_l = driver_frames_l[recipe.driver_left]

        for side in ("L", "R"):
            bone = recipe.bone_left if side == "L" else recipe.bone_left.replace("_L_", "_R_")
            driver = recipe.driver_left if side == "L" else recipe.driver_left.replace("_L_", "_R_")
            if (
                bone not in bone_parents
                or driver not in bone_parents
                or bone == driver
                or _is_ancestor(bone, driver, bone_parents)
            ):
                continue

            drv_axes = bone_axes.get(driver) if bone_axes else None
            own_axes = bone_axes.get(bone) if bone_axes else None

            # 1. Resolve driver input rotation axis + sign (mirrored on Right via pseudovector reflection)
            canon_in = _canon_axis_for_driver_dir(recipe.from_dir)
            in_vec_l = _anatomical_dir_vector(recipe.from_dir, drv_frame_l)
            if drv_axes is not None and in_vec_l is not None:
                in_vec = in_vec_l if side == "L" else mirror_sagittal_rot_axis(in_vec_l)
                from_axis, s_in = detect_twist_axis(drv_axes, in_vec, default_axis=canon_in)
            else:
                from_axis = canon_in
                s_in = 1 if side == "L" else _canon_mirror_sign(canon_in, "ROTATION")

            fmin_raw = math.radians(recipe.from_deg[0])
            fmax_raw = math.radians(recipe.from_deg[1])

            # 2. Resolve each owner output axis + sign dynamically against actual owner rest basis
            is_scale = recipe.map_to == "SCALE"
            is_rot = recipe.map_to == "ROTATION"
            mapped_outputs: list[tuple[str, float, float]] = []
            used_axes: set[str] = set()
            final_fmin = fmin_raw
            final_fmax = fmax_raw

            for dir_key, dir_sign, canon_out, val_min, val_max in recipe.channels:
                to_a = math.radians(val_min) if is_rot else val_min
                to_b = math.radians(val_max) if is_rot else val_max

                if is_scale and dir_key == "uniform":
                    final_fmin, final_fmax, out_a, out_b = _remap_range_for_signs(
                        fmin_raw, fmax_raw, to_a, to_b, s_in, 1, is_scale=True
                    )
                    for ax in ("X", "Y", "Z"):
                        mapped_outputs.append((ax, out_a, out_b))
                        used_axes.add(ax)
                    continue

                if dir_key == "other":
                    remaining = [ax for ax in ("X", "Y", "Z") if ax not in used_axes]
                    out_axis = remaining[0] if remaining else canon_out
                    s_out = 1
                else:
                    out_vec_l = _anatomical_dir_vector(dir_key, drv_frame_l)
                    if own_axes is not None and out_vec_l is not None:
                        if dir_sign < 0:
                            out_vec_l = (-out_vec_l[0], -out_vec_l[1], -out_vec_l[2])
                        if side == "L":
                            out_vec = out_vec_l
                        elif is_rot:
                            out_vec = mirror_sagittal_rot_axis(out_vec_l)
                        else:
                            out_vec = mirror_sagittal_vec(out_vec_l)
                        out_axis, s_out = detect_twist_axis(own_axes, out_vec, default_axis=canon_out)
                        if is_scale:
                            s_out = 1
                    else:
                        out_axis = canon_out
                        s_out = 1 if side == "L" else _canon_mirror_sign(canon_out, recipe.map_to)

                final_fmin, final_fmax, out_a, out_b = _remap_range_for_signs(
                    fmin_raw, fmax_raw, to_a, to_b, s_in, s_out, is_scale=is_scale
                )
                mapped_outputs.append((out_axis, out_a, out_b))
                used_axes.add(out_axis)

            idx = per_bone_idx.get(bone, 0) + 1
            per_bone_idx[bone] = idx
            specs.append(
                CorrectiveTransformSpec(
                    bone=bone,
                    target=driver,
                    map_to=recipe.map_to,
                    from_axis=from_axis,
                    from_min_rad=final_fmin,
                    from_max_rad=final_fmax,
                    outputs=tuple(mapped_outputs),
                    name=f"{CORR_PREFIX}{recipe.map_to[:3]}_{idx:02d}",
                )
            )

    return specs


def plan_helper_rig(
    bone_parents: dict[str, str | None],
    *,
    bone_heads: dict[str, Vec3] | None = None,
    bone_axes: dict[str, Axes3] | None = None,
    enable_roll: bool = True,
    enable_bend: bool = True,
    enable_gm_orbits: bool = True,
    enable_correctives: bool = True,
) -> HelperRigPlan:
    """Build a complete, cycle-free, deterministic plan of constraints, orbits, and correctives.

    Safe to call in pure Python without Blender. Guarantees:
    - Every referenced bone exists in `bone_parents`.
    - No direct or indirect dependency cycles.
    - `GM_*` garment-surface helpers are constrained by default (`enable_gm_orbits=True`) so
      sleeves, pant cuffs, armpits, shoulders, elbows, knees, and hips track their underlying
      `RB_*`/`MH_*`/`BM_*` helpers and joint pivots cleanly; pass `enable_gm_orbits=False`
      (`--no-gm-orbits`) to keep `GM_*` rigidly parented instead.
    - No orphaned `SixNG_TGT_*` mechanism bones when `enable_correctives=True` supersedes
      `MH_*_Knee` / `MH_*_KneeCrease`, and no unused `SixNG_PIVOT_*` bones.
    - Every constraint name and mechanism bone name starts with `SixNG_`.
    """
    if not bone_parents:
        return HelperRigPlan(constraints=(), pivots=(), orbits=(), correctives=())

    correctives: list[CorrectiveTransformSpec] = (
        _plan_corrective_muscles(bone_parents, bone_heads, bone_axes) if enable_correctives else []
    )
    corrective_bones = {c.bone for c in correctives}

    constraints: list[ConstraintSpec] = []
    pivots_by_key: dict[tuple[str, str], PivotSpec] = {}
    orbits: list[OrbitSpec] = []

    for bone_name in bone_parents:
        if bone_name.startswith(CONSTRAINT_PREFIX):
            continue
        base = strip_duplicate_suffix(bone_name)

        # 1. RB_* roll bones (quaternion SWING_TWIST_* TRANSFORM on dynamic longitudinal axis)
        if enable_roll and base.startswith("RB_"):
            rb_match = _match_rb_roll_spec(base)
            if rb_match is not None:
                driver, influence, base_invert = rb_match
                if (
                    driver in bone_parents
                    and driver != bone_name
                    and not _is_ancestor(bone_name, driver, bone_parents)
                ):
                    axis, drv_axis, flip_sign, use_owner_orient = _resolve_twist_axis_for_pair(
                        bone_name, driver, bone_heads, bone_axes
                    )
                    constraints.append(
                        ConstraintSpec(
                            bone=bone_name,
                            target=driver,
                            kind="roll_twist",
                            influence=influence,
                            invert=(base_invert ^ flip_sign),
                            axis=axis,
                            use_owner_orient=use_owner_orient,
                            category="roll",
                            name=f"{CONSTRAINT_PREFIX}Roll_Twist",
                            driver_axis=drv_axis,
                        )
                    )
            continue

        if not enable_bend:
            continue

        # 2a. GM_* garment helpers that directly track an underlying constrained RB_*/MH_*/BM_*
        # body helper (forearm/wrist roll+swing, posterior calf bulge, armpit, patella, deltoid, butt).
        if enable_gm_orbits and base.startswith("GM_"):
            gm_follow = _match_gm_helper_follow(
                base, bone_name, bone_parents, corrective_bones=corrective_bones
            )
            if gm_follow is not None:
                helper_bone, driver, cname, inherit_scale = gm_follow
                if (
                    driver in bone_parents
                    and driver != bone_name
                    and not _is_ancestor(bone_name, driver, bone_parents)
                ):
                    orbits.append(
                        OrbitSpec(
                            bone=bone_name,
                            pivot_name=helper_bone,
                            target_name=make_mechanism_target_name(bone_name),
                            driver=driver,
                            constraint_name=cname,
                            inherit_scale=inherit_scale,
                        )
                    )
                    continue

        # 2b. Surface-offset elbow / knee / shoulder / wrist / ankle helpers -> joint-center orbit pivot
        # Skip GM_* garment helpers when `enable_gm_orbits=False`, and skip bones already handled
        # by `SixNG_Corr_*` TRANSFORM constraints (zero orphaned targets!).
        orbit_joint = _match_orbit_joint(base, include_gm=enable_gm_orbits)
        if orbit_joint is not None:
            if base in _CORRECTIVE_SUPERSEDED_ORBITS and bone_name in corrective_bones:
                continue
            side, joint_kind = orbit_joint
            pivot = pivots_by_key.get(orbit_joint)
            if pivot is None:
                pivot = _pivot_def_for_joint(side, joint_kind, bone_parents)
            if (
                pivot is not None
                and bone_name != pivot.parent
                and bone_name != pivot.driver
                and not _is_ancestor(bone_name, pivot.parent, bone_parents)
                and not _is_ancestor(bone_name, pivot.driver, bone_parents)
            ):
                pivots_by_key[orbit_joint] = pivot
                orbits.append(
                    OrbitSpec(
                        bone=bone_name,
                        pivot_name=pivot.name,
                        target_name=make_mechanism_target_name(bone_name),
                        driver=pivot.driver,
                        constraint_name=f"{CONSTRAINT_PREFIX}Orbit_Half",
                    )
                )
            continue

        # 3. Joint-centered MH_* helpers (wrists, fingers, butt, toe)
        if base.startswith("MH_"):
            bend_match = _match_direct_bend(base, bone_name, bone_parents)
            if bend_match is None:
                continue
            driver, influence, kind = bend_match
            if (
                driver not in bone_parents
                or driver == bone_name
                or _is_ancestor(bone_name, driver, bone_parents)
                or _is_ancestor(driver, bone_name, bone_parents)
            ):
                continue

            if kind == "bend_swing":
                axis, drv_axis, _flip, use_owner_orient = _resolve_twist_axis_for_pair(
                    bone_name, driver, bone_heads, bone_axes
                )
                cname = f"{CONSTRAINT_PREFIX}Bend_Swing"
            else:
                axis = "X"
                drv_axis = "X"
                use_owner_orient = True
                cname = f"{CONSTRAINT_PREFIX}Bend_Follow"

            constraints.append(
                ConstraintSpec(
                    bone=bone_name,
                    target=driver,
                    kind=kind,
                    influence=influence,
                    invert=False,
                    axis=axis,
                    use_owner_orient=use_owner_orient,
                    category="bend",
                    name=cname,
                    driver_axis=drv_axis,
                )
            )

    # Attach gentle crease/cushion correctives to `SixNG_PIVOT_{L,R}_KneeBack` (popliteal
    # compression so rear knee helpers tuck cleanly instead of swinging up into the thigh)
    # and `SixNG_PIVOT_{L,R}_HipFront` (anterior hip-flex cushion so front pelvis helpers
    # sitting above the hip joint clear the rising thigh instead of swinging backward into it).
    if enable_correctives:
        calf_frame_l = compute_driver_anatomical_frame("SKEL_L_Calf", bone_heads)
        thigh_frame_l = compute_driver_anatomical_frame("SKEL_L_Thigh", bone_heads)
        for side in ("L", "R"):
            piv = pivots_by_key.get((side, "KneeBack"))
            if piv is not None:
                driver = piv.driver
                drv_axes = bone_axes.get(driver) if bone_axes else None
                in_vec_l = _anatomical_dir_vector("flex", calf_frame_l)
                if drv_axes is not None and in_vec_l is not None:
                    in_vec = in_vec_l if side == "L" else mirror_sagittal_rot_axis(in_vec_l)
                    from_axis, s_in = detect_twist_axis(drv_axes, in_vec, default_axis="Y")
                else:
                    from_axis = "Y"
                    s_in = 1 if side == "L" else _canon_mirror_sign("Y", "ROTATION")
                fmin, fmax, sc_a, sc_b = _remap_range_for_signs(
                    math.radians(-130.0), math.radians(0.0), 0.58, 1.0, s_in, 1, is_scale=True
                )
                correctives.append(
                    CorrectiveTransformSpec(
                        bone=piv.name,
                        target=driver,
                        map_to="SCALE",
                        from_axis=from_axis,
                        from_min_rad=fmin,
                        from_max_rad=fmax,
                        outputs=(("X", sc_a, sc_b), ("Y", sc_a, sc_b), ("Z", sc_a, sc_b)),
                        name=f"{CORR_PREFIX}KneeCrease",
                    )
                )

            hip_piv = pivots_by_key.get((side, "HipFront"))
            if hip_piv is not None:
                # `SixNG_PIVOT_{L,R}_HipFront` is initialized with `SKEL_{L,R}_Thigh`'s rest basis.
                driver = hip_piv.driver
                drv_axes = bone_axes.get(driver) if bone_axes else None
                in_vec_l = _anatomical_dir_vector("flex", thigh_frame_l)
                if drv_axes is not None and in_vec_l is not None:
                    in_vec = in_vec_l if side == "L" else mirror_sagittal_rot_axis(in_vec_l)
                    from_axis, s_in = detect_twist_axis(drv_axes, in_vec, default_axis="Y")
                else:
                    from_axis = "Y"
                    s_in = 1 if side == "L" else _canon_mirror_sign("Y", "ROTATION")
                # Cushion forward (-back) by 3.0 cm and upward (-along) by 1.5 cm at +100 deg flex
                out_specs: list[tuple[str, float, float]] = []
                fmin_h = math.radians(0.0)
                fmax_h = math.radians(100.0)
                for dir_key, canon_ax, mag in (("back", "Z", -0.030), ("along", "X", -0.015)):
                    vec_l = _anatomical_dir_vector(dir_key, thigh_frame_l)
                    if drv_axes is not None and vec_l is not None:
                        vec = vec_l if side == "L" else mirror_sagittal_vec(vec_l)
                        out_ax, s_out = detect_twist_axis(drv_axes, vec, default_axis=canon_ax)
                    else:
                        out_ax = canon_ax
                        s_out = 1 if side == "L" else _canon_mirror_sign(canon_ax, "LOCATION")
                    fmin_h, fmax_h, lo, hi = _remap_range_for_signs(
                        math.radians(0.0), math.radians(100.0), 0.0, mag, s_in, s_out
                    )
                    out_specs.append((out_ax, lo, hi))
                correctives.append(
                    CorrectiveTransformSpec(
                        bone=hip_piv.name,
                        target=driver,
                        map_to="LOCATION",
                        from_axis=from_axis,
                        from_min_rad=fmin_h,
                        from_max_rad=fmax_h,
                        outputs=tuple(out_specs),
                        name=f"{CORR_PREFIX}HipFrontCushion",
                    )
                )

    return HelperRigPlan(
        constraints=tuple(constraints),
        pivots=tuple(pivots_by_key.values()),
        orbits=tuple(orbits),
        correctives=tuple(correctives),
    )


def plan_helper_constraints(
    bone_parents: dict[str, str | None],
    *,
    bone_heads: dict[str, Vec3] | None = None,
    bone_axes: dict[str, Axes3] | None = None,
    enable_roll: bool = True,
    enable_bend: bool = True,
    enable_gm_orbits: bool = True,
    enable_correctives: bool = True,
) -> list[ConstraintSpec]:
    """Return the direct `ConstraintSpec` list from `plan_helper_rig`."""
    return list(
        plan_helper_rig(
            bone_parents,
            bone_heads=bone_heads,
            bone_axes=bone_axes,
            enable_roll=enable_roll,
            enable_bend=enable_bend,
            enable_gm_orbits=enable_gm_orbits,
            enable_correctives=enable_correctives,
        ).constraints
    )


# ---------------------------------------------------------------------------
# Blender implementation (imported lazily so pure-Python tests run standalone)
# ---------------------------------------------------------------------------


def _orthonormalize_mat4(mat):
    from mathutils import Matrix

    x_col = (mat[0][0], mat[1][0], mat[2][0])
    y_col = (mat[0][1], mat[1][1], mat[2][1])
    ex = _norm3(x_col) or (1.0, 0.0, 0.0)
    d = _dot3(y_col, ex)
    y_orth = (y_col[0] - ex[0] * d, y_col[1] - ex[1] * d, y_col[2] - ex[2] * d)
    ey = _norm3(y_orth)
    if ey is None:
        alt = (1.0, 0.0, 0.0) if abs(ex[0]) < 0.9 else (0.0, 1.0, 0.0)
        da = _dot3(alt, ex)
        ey = _norm3((alt[0] - ex[0] * da, alt[1] - ex[1] * da, alt[2] - ex[2] * da)) or (0.0, 1.0, 0.0)
    ez = _norm3(_cross3(ex, ey)) or (0.0, 0.0, 1.0)
    tx, ty, tz = mat[0][3], mat[1][3], mat[2][3]
    return Matrix(
        (
            (ex[0], ey[0], ez[0], tx),
            (ex[1], ey[1], ez[1], ty),
            (ex[2], ey[2], ez[2], tz),
            (0.0, 0.0, 0.0, 1.0),
        )
    )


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


def _find_target_armature(explicit=None):
    import bpy

    if explicit is not None:
        return explicit

    arm = _armature_of_object(bpy.context.active_object)
    if arm is not None:
        return arm

    for obj in bpy.context.selected_objects:
        arm = _armature_of_object(obj)
        if arm is not None:
            return arm

    armatures = [obj for obj in bpy.context.scene.objects if obj.type == "ARMATURE"]
    for arm in armatures:
        if any(b.name.startswith("SKEL_") for b in arm.data.bones):
            return arm
    if armatures:
        return armatures[0]
    raise RuntimeError("no armature found in the scene; pass a SixNG .glb or select an armature")


def _extract_armature_geometry(
    arm,
) -> tuple[dict[str, str | None], dict[str, Vec3], dict[str, Axes3]]:
    """Read parent map, head positions, and normalized local axes for all non-mechanism bones."""
    bone_parents: dict[str, str | None] = {}
    bone_heads: dict[str, Vec3] = {}
    bone_axes: dict[str, Axes3] = {}
    for b in arm.data.bones:
        if b.name.startswith(CONSTRAINT_PREFIX):
            continue
        bone_parents[b.name] = b.parent.name if b.parent is not None else None
        h = b.head_local
        bone_heads[b.name] = (float(h.x), float(h.y), float(h.z))
        m3 = b.matrix_local.to_3x3().normalized()
        bone_axes[b.name] = (
            (float(m3[0][0]), float(m3[1][0]), float(m3[2][0])),
            (float(m3[0][1]), float(m3[1][1]), float(m3[2][1])),
            (float(m3[0][2]), float(m3[1][2]), float(m3[2][2])),
        )
    return bone_parents, bone_heads, bone_axes


def _get_or_create_mechanism_collection(arm):
    """Return a hidden bone collection `SixNG_Mechanisms` on `arm.data` (Blender 4.0+)."""
    colls = getattr(arm.data, "collections", None)
    if colls is None:
        return None
    coll = colls.get(MECHANISM_COLLECTION)
    if coll is None:
        coll = colls.new(MECHANISM_COLLECTION)
    coll.is_visible = False
    return coll


def _assign_bone_to_mechanism_collection(arm, bone, mech_coll) -> None:
    if mech_coll is None:
        return
    for coll in list(getattr(bone, "collections", ())):
        if coll != mech_coll:
            try:
                coll.unassign(bone)
            except Exception:
                pass
    try:
        mech_coll.assign(bone)
    except Exception:
        pass


def _remove_mechanism_bones_and_collection(arm) -> int:
    """Delete all `SixNG_*` mechanism bones and remove `SixNG_Mechanisms` if empty."""
    import bpy

    mech_names = [b.name for b in arm.data.bones if b.name.startswith(CONSTRAINT_PREFIX)]
    removed_bones = 0
    if mech_names:
        prev_mode = bpy.context.mode
        prev_active = bpy.context.view_layer.objects.active
        prev_selected = [o for o in bpy.context.scene.objects if o.select_get()]
        prev_hidden = arm.hide_viewport

        if bpy.context.mode != "OBJECT":
            bpy.ops.object.mode_set(mode="OBJECT")
        arm.hide_viewport = False
        bpy.ops.object.select_all(action="DESELECT")
        arm.select_set(True)
        bpy.context.view_layer.objects.active = arm

        bpy.ops.object.mode_set(mode="EDIT")
        eb = arm.data.edit_bones
        for name in mech_names:
            b = eb.get(name)
            if b is not None:
                eb.remove(b)
                removed_bones += 1
        bpy.ops.object.mode_set(mode="OBJECT")

        arm.hide_viewport = prev_hidden
        bpy.ops.object.select_all(action="DESELECT")
        for o in prev_selected:
            if o.name in bpy.data.objects:
                o.select_set(True)
        if prev_active is not None and prev_active.name in bpy.data.objects:
            bpy.context.view_layer.objects.active = prev_active
        if prev_mode == "POSE" and prev_active == arm:
            bpy.ops.object.mode_set(mode="POSE")

    colls = getattr(arm.data, "collections", None)
    if colls is not None:
        coll = colls.get(MECHANISM_COLLECTION)
        if coll is not None and len(getattr(coll, "bones", ())) == 0:
            try:
                colls.remove(coll)
            except Exception:
                pass
    return removed_bones


def clear_helper_constraints(arm=None) -> dict:
    """Remove all `SixNG_*` constraints (including `SixNG_Corr_*`) and mechanism bones."""
    import bpy

    target_arm = _find_target_armature(arm)
    removed = 0
    bones_touched = 0
    for pb in target_arm.pose.bones:
        to_remove = [c for c in pb.constraints if c.name.startswith(CONSTRAINT_PREFIX)]
        if to_remove:
            bones_touched += 1
            for c in to_remove:
                pb.constraints.remove(c)
                removed += 1

    removed_bones = _remove_mechanism_bones_and_collection(target_arm)
    bpy.context.view_layer.update()
    report = {
        "armature": target_arm.name,
        "removed_constraints": removed,
        "removed_mechanism_bones": removed_bones,
        "bones_touched": bones_touched,
    }
    print(
        f"clear_helper_constraints: '{target_arm.name}' removed {removed} SixNG constraints "
        f"from {bones_touched} bones and {removed_bones} mechanism bones"
    )
    return report


def _create_direct_constraint(arm, pb, spec: ConstraintSpec) -> None:
    """Instantiate one direct native Blender helper constraint matching `spec`.

    `roll_twist` uses a `TRANSFORM` constraint with quaternion `SWING_TWIST_{X,Y,Z}`
    decomposition so pure arm raises and thigh lifts never induce spurious Euler twist
    bleed. `bend_follow` and `bend_swing` use `COPY_ROTATION`.
    """
    if spec.kind == "roll_twist":
        drv_axis = spec.driver_axis or spec.axis
        own_axis = spec.axis
        c = pb.constraints.new("TRANSFORM")
        c.name = spec.name or f"{CONSTRAINT_PREFIX}Roll_Twist"
        c.target = arm
        c.subtarget = spec.target
        c.target_space = "LOCAL"
        c.owner_space = "LOCAL"
        c.map_from = "ROTATION"
        c.from_rotation_mode = f"SWING_TWIST_{drv_axis}"
        c.map_to = "ROTATION"
        c.to_euler_order = twist_euler_order(own_axis)
        c.mix_mode_rot = "AFTER"
        c.use_motion_extrapolate = False
        c.influence = 1.0

        c.from_min_x_rot = -math.pi if drv_axis == "X" else 0.0
        c.from_max_x_rot = math.pi if drv_axis == "X" else 0.0
        c.from_min_y_rot = -math.pi if drv_axis == "Y" else 0.0
        c.from_max_y_rot = math.pi if drv_axis == "Y" else 0.0
        c.from_min_z_rot = -math.pi if drv_axis == "Z" else 0.0
        c.from_max_z_rot = math.pi if drv_axis == "Z" else 0.0

        c.map_to_x_from = drv_axis
        c.map_to_y_from = drv_axis
        c.map_to_z_from = drv_axis

        max_out = math.pi * spec.influence
        to_lo, to_hi = (max_out, -max_out) if spec.invert else (-max_out, max_out)
        c.to_min_x_rot, c.to_max_x_rot = (to_lo, to_hi) if own_axis == "X" else (0.0, 0.0)
        c.to_min_y_rot, c.to_max_y_rot = (to_lo, to_hi) if own_axis == "Y" else (0.0, 0.0)
        c.to_min_z_rot, c.to_max_z_rot = (to_lo, to_hi) if own_axis == "Z" else (0.0, 0.0)
        return

    c = pb.constraints.new("COPY_ROTATION")
    c.name = spec.name or f"{CONSTRAINT_PREFIX}Helper"
    c.target = arm
    c.subtarget = spec.target
    c.influence = spec.influence

    if spec.kind == "bend_follow":
        c.use_x = True
        c.use_y = True
        c.use_z = True
        c.invert_x = False
        c.invert_y = False
        c.invert_z = False
        c.target_space = "LOCAL_OWNER_ORIENT"
        c.owner_space = "LOCAL"
        c.mix_mode = "AFTER"
    elif spec.kind == "bend_swing":
        c.use_x = spec.axis != "X"
        c.use_y = spec.axis != "Y"
        c.use_z = spec.axis != "Z"
        c.invert_x = False
        c.invert_y = False
        c.invert_z = False
        c.euler_order = twist_euler_order(spec.axis)
        c.target_space = "LOCAL_OWNER_ORIENT" if spec.use_owner_orient else "LOCAL"
        c.owner_space = "LOCAL"
        c.mix_mode = "AFTER"
    else:
        raise ValueError(f"unsupported constraint kind: {spec.kind!r}")


def _create_corrective_transform(arm, pb, spec: CorrectiveTransformSpec) -> None:
    """Instantiate one Blender `TRANSFORM` corrective muscle constraint matching `spec`."""
    c = pb.constraints.new("TRANSFORM")
    c.name = spec.name
    c.target = arm
    c.subtarget = spec.target
    c.target_space = "LOCAL"
    c.owner_space = "LOCAL"
    c.map_from = "ROTATION"
    c.from_rotation_mode = "QUATERNION"
    c.map_to = spec.map_to
    c.to_euler_order = "AUTO"
    c.use_motion_extrapolate = False
    c.mix_mode = "ADD"
    c.mix_mode_rot = "ADD"
    # Always MULTIPLY scales so native Body_Shapes scales on --rig clean/native stay intact!
    c.mix_mode_scale = "MULTIPLY"
    c.influence = spec.influence

    # Set source rotation range on `spec.from_axis` only
    c.from_min_x_rot = spec.from_min_rad if spec.from_axis == "X" else 0.0
    c.from_max_x_rot = spec.from_max_rad if spec.from_axis == "X" else 0.0
    c.from_min_y_rot = spec.from_min_rad if spec.from_axis == "Y" else 0.0
    c.from_max_y_rot = spec.from_max_rad if spec.from_axis == "Y" else 0.0
    c.from_min_z_rot = spec.from_min_rad if spec.from_axis == "Z" else 0.0
    c.from_max_z_rot = spec.from_max_rad if spec.from_axis == "Z" else 0.0

    # Route all output channels from `spec.from_axis`
    c.map_to_x_from = spec.from_axis
    c.map_to_y_from = spec.from_axis
    c.map_to_z_from = spec.from_axis

    out_map = {ax: (lo, hi) for ax, lo, hi in spec.outputs}
    if spec.map_to == "ROTATION":
        c.to_min_x_rot, c.to_max_x_rot = out_map.get("X", (0.0, 0.0))
        c.to_min_y_rot, c.to_max_y_rot = out_map.get("Y", (0.0, 0.0))
        c.to_min_z_rot, c.to_max_z_rot = out_map.get("Z", (0.0, 0.0))
    elif spec.map_to == "LOCATION":
        c.to_min_x, c.to_max_x = out_map.get("X", (0.0, 0.0))
        c.to_min_y, c.to_max_y = out_map.get("Y", (0.0, 0.0))
        c.to_min_z, c.to_max_z = out_map.get("Z", (0.0, 0.0))
    elif spec.map_to == "SCALE":
        c.to_min_x_scale, c.to_max_x_scale = out_map.get("X", (1.0, 1.0))
        c.to_min_y_scale, c.to_max_y_scale = out_map.get("Y", (1.0, 1.0))
        c.to_min_z_scale, c.to_max_z_scale = out_map.get("Z", (1.0, 1.0))
    else:
        raise ValueError(f"unsupported corrective map_to: {spec.map_to!r}")


def _build_orbit_mechanisms(
    arm,
    pivots: tuple[PivotSpec, ...],
    orbits: tuple[OrbitSpec, ...],
) -> tuple[int, int]:
    """Create hidden non-deform joint pivots + rest-offset targets and wire `COPY_TRANSFORMS`."""
    import bpy

    if not orbits:
        return 0, 0

    bpy.context.view_layer.update()

    from mathutils import Matrix

    def _inv_delta_for_bone(bname: str):
        pb_par = arm.pose.bones.get(bname)
        b_par = arm.data.bones.get(bname)
        if pb_par is not None and b_par is not None and abs(pb_par.matrix.determinant()) > 1e-12:
            return b_par.matrix_local @ pb_par.matrix.inverted()
        return Matrix.Identity(4)

    pivot_edit_mats: dict[str, object] = {}
    pivot_parent_inv_delta: dict[str, object] = {}
    for p in pivots:
        inv_delta = _inv_delta_for_bone(p.parent)
        pivot_parent_inv_delta[p.name] = inv_delta

        pb_piv = arm.pose.bones.get(p.pivot_bone)
        base_m = pb_piv.matrix if pb_piv is not None else arm.data.bones[p.pivot_bone].matrix_local
        pivot_edit_mats[p.name] = _orthonormalize_mat4(inv_delta @ base_m)

    orbit_edit_mats: dict[str, object] = {}
    orbit_scales: dict[str, tuple[float, float, float]] = {}
    orbit_lens: dict[str, float] = {}
    for o in orbits:
        pb = arm.pose.bones.get(o.bone)
        bone = arm.data.bones.get(o.bone)
        if pb is None or bone is None:
            continue
        inv_delta = pivot_parent_inv_delta.get(o.pivot_name)
        if inv_delta is None:
            inv_delta = _inv_delta_for_bone(o.pivot_name)
        orbit_edit_mats[o.bone] = _orthonormalize_mat4(inv_delta @ pb.matrix)
        orbit_scales[o.bone] = (float(pb.scale.x), float(pb.scale.y), float(pb.scale.z))
        orbit_lens[o.bone] = max(float(bone.length), 0.02)

    prev_mode = bpy.context.mode
    prev_active = bpy.context.view_layer.objects.active
    prev_selected = [o for o in bpy.context.scene.objects if o.select_get()]
    prev_hidden = arm.hide_viewport

    if bpy.context.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    arm.hide_viewport = False
    bpy.ops.object.select_all(action="DESELECT")
    arm.select_set(True)
    bpy.context.view_layer.objects.active = arm

    bpy.ops.object.mode_set(mode="EDIT")
    eb = arm.data.edit_bones
    created_mech_names: list[str] = []

    for p in pivots:
        par_eb = eb.get(p.parent)
        if par_eb is None:
            continue
        nb = eb.new(p.name)
        nb.use_deform = False
        nb.use_connect = False
        nb.parent = par_eb
        nb.head = (0.0, 0.0, 0.0)
        nb.tail = (0.0, 0.04, 0.0)
        nb.matrix = pivot_edit_mats[p.name]
        created_mech_names.append(nb.name)

    for o in orbits:
        if o.bone not in orbit_edit_mats:
            continue
        piv_eb = eb.get(o.pivot_name)
        if piv_eb is None:
            continue
        tb = eb.new(o.target_name)
        tb.use_deform = False
        tb.use_connect = False
        tb.parent = piv_eb
        tb.inherit_scale = o.inherit_scale
        tb.head = (0.0, 0.0, 0.0)
        tb.tail = (0.0, orbit_lens[o.bone], 0.0)
        tb.matrix = orbit_edit_mats[o.bone]
        created_mech_names.append(tb.name)

    bpy.ops.object.mode_set(mode="OBJECT")

    mech_coll = _get_or_create_mechanism_collection(arm)
    for mname in created_mech_names:
        bone = arm.data.bones.get(mname)
        if bone is not None:
            bone.use_deform = False
            _assign_bone_to_mechanism_collection(arm, bone, mech_coll)

    for p in pivots:
        pb_piv = arm.pose.bones.get(p.name)
        if pb_piv is None or p.driver not in arm.pose.bones:
            continue
        c = pb_piv.constraints.new("COPY_ROTATION")
        c.name = f"{CONSTRAINT_PREFIX}Pivot_Half"
        c.target = arm
        c.subtarget = p.driver
        c.use_x = True
        c.use_y = True
        c.use_z = True
        c.invert_x = False
        c.invert_y = False
        c.invert_z = False
        c.target_space = "LOCAL_OWNER_ORIENT"
        c.owner_space = "LOCAL"
        c.mix_mode = "AFTER"
        c.influence = p.influence

    orbit_constraints = 0
    for o in orbits:
        pb_tgt = arm.pose.bones.get(o.target_name)
        pb_hlp = arm.pose.bones.get(o.bone)
        if pb_tgt is None or pb_hlp is None:
            continue
        if o.bone in orbit_scales:
            pb_tgt.scale = orbit_scales[o.bone]
        c = pb_hlp.constraints.new("COPY_TRANSFORMS")
        c.name = o.constraint_name
        c.target = arm
        c.subtarget = o.target_name
        c.mix_mode = "REPLACE"
        c.target_space = "WORLD"
        c.owner_space = "WORLD"
        c.influence = 1.0
        orbit_constraints += 1

    arm.hide_viewport = prev_hidden
    bpy.ops.object.select_all(action="DESELECT")
    for obj in prev_selected:
        if obj.name in bpy.data.objects:
            obj.select_set(True)
    if prev_active is not None and prev_active.name in bpy.data.objects:
        bpy.context.view_layer.objects.active = prev_active
    if prev_mode == "POSE" and prev_active == arm:
        bpy.ops.object.mode_set(mode="POSE")

    return len(created_mech_names), orbit_constraints


def apply_helper_constraints(
    arm=None,
    *,
    enable_roll: bool = True,
    enable_bend: bool = True,
    enable_gm_orbits: bool = True,
    enable_correctives: bool = True,
) -> dict:
    """Apply native Blender Pose Constraints, orbit pivots, and corrective muscle transforms.

    Idempotent: clears any prior `SixNG_*` constraints & mechanism bones first,
    then builds fresh constraints adapted to the armature's actual bone axes.
    """
    import bpy

    target_arm = _find_target_armature(arm)
    cleared = clear_helper_constraints(target_arm)

    bone_parents, bone_heads, bone_axes = _extract_armature_geometry(target_arm)
    plan = plan_helper_rig(
        bone_parents,
        bone_heads=bone_heads,
        bone_axes=bone_axes,
        enable_roll=enable_roll,
        enable_bend=enable_bend,
        enable_gm_orbits=enable_gm_orbits,
        enable_correctives=enable_correctives,
    )

    roll_count = 0
    direct_bend_count = 0
    for spec in plan.constraints:
        pb = target_arm.pose.bones.get(spec.bone)
        if pb is None or spec.target not in target_arm.pose.bones:
            continue
        _create_direct_constraint(target_arm, pb, spec)
        if spec.category == "roll":
            roll_count += 1
        else:
            direct_bend_count += 1

    corrective_count = 0
    mech_correctives: list[CorrectiveTransformSpec] = []
    for cspec in plan.correctives:
        if cspec.bone.startswith(CONSTRAINT_PREFIX):
            mech_correctives.append(cspec)
            continue
        pb = target_arm.pose.bones.get(cspec.bone)
        if pb is None or cspec.target not in target_arm.pose.bones:
            continue
        _create_corrective_transform(target_arm, pb, cspec)
        corrective_count += 1

    mech_bones, orbit_count = _build_orbit_mechanisms(target_arm, plan.pivots, plan.orbits)
    for cspec in mech_correctives:
        pb = target_arm.pose.bones.get(cspec.bone)
        if pb is None or cspec.target not in target_arm.pose.bones:
            continue
        _create_corrective_transform(target_arm, pb, cspec)
        corrective_count += 1
    bpy.context.view_layer.update()

    bend_total = direct_bend_count + orbit_count
    total = roll_count + bend_total + corrective_count
    report = {
        "armature": target_arm.name,
        "cleared_prior": cleared["removed_constraints"],
        "cleared_prior_mechanism_bones": cleared["removed_mechanism_bones"],
        "roll_constraints": roll_count,
        "bend_constraints": bend_total,
        "orbit_constraints": orbit_count,
        "corrective_constraints": corrective_count,
        "pivot_bones": len(plan.pivots),
        "mechanism_bones": mech_bones,
        "total_constraints": total,
    }
    print(
        f"apply_helper_constraints: '{target_arm.name}' wired {total} helper constraints "
        f"(roll={roll_count}, orbit={orbit_count} via {len(plan.pivots)} pivots, "
        f"direct_bend={direct_bend_count}, correctives={corrective_count}, mech_bones={mech_bones})"
    )
    return report


def main(argv: list[str]) -> None:
    import bpy

    opts = parse_args(argv)
    if opts["model"]:
        bpy.ops.wm.read_factory_settings(use_empty=True)
        bpy.ops.import_scene.gltf(filepath=opts["model"])

    if opts["clear"]:
        clear_helper_constraints()
    else:
        apply_helper_constraints(
            enable_roll=opts["enable_roll"],
            enable_bend=opts["enable_bend"],
            enable_gm_orbits=opts["enable_gm_orbits"],
            enable_correctives=opts["enable_correctives"],
        )

    if opts["save"]:
        save_dir = os.path.dirname(os.path.abspath(opts["save"]))
        if save_dir:
            os.makedirs(save_dir, exist_ok=True)
        bpy.ops.wm.save_as_mainfile(filepath=opts["save"])
        print(f"saved blend: {opts['save']}")


_REGISTERED_CLASSES: tuple = ()


def _define_ui_classes():
    import bpy
    from bpy.props import BoolProperty
    from bpy.types import Operator, Panel, PropertyGroup

    class SIXNGHelperConstraintSettings(PropertyGroup):
        __annotations__ = {
            "enable_roll": BoolProperty(
                name="Roll Bones (RB_*)",
                default=True,
                description="Wire quaternion SWING_TWIST fractional roll constraints on RB_* wrist, shoulder, and thigh chains",
            ),
            "enable_bend": BoolProperty(
                name="Joint Helpers (MH_*)",
                default=True,
                description="Wire joint-center orbit pivots on MH_* body helpers plus wrist, finger, butt, and toe follow",
            ),
            "enable_gm_orbits": BoolProperty(
                name="Garment Helpers (GM_*)",
                default=True,
                description="Track underlying RB_*/MH_*/BM_* body helpers and joint pivots on GM_* sleeves, pant cuffs, elbows, knees, shoulders, armpits, and hips",
            ),
            "enable_correctives": BoolProperty(
                name="Corrective Muscles (TRANSFORM)",
                default=True,
                description="Wire mirrored, axis-adaptive TRANSFORM constraints on shoulder, torso, hip, calf, and knee muscle helpers",
            ),
        }

    class SIXNG_OT_apply_helper_constraints(Operator):
        bl_idname = "sixng.apply_helper_constraints"
        bl_label = "Apply Helper Constraints"
        bl_description = "Wire native Blender Pose Constraints onto RB_*, MH_*, GM_*, and BM_* helpers (select armature or any child mesh)"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context):
            p = context.scene.sixng_helper_constraint_settings
            try:
                rep = apply_helper_constraints(
                    enable_roll=p.enable_roll,
                    enable_bend=p.enable_bend,
                    enable_gm_orbits=p.enable_gm_orbits,
                    enable_correctives=p.enable_correctives,
                )
            except Exception as exc:
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}
            self.report(
                {"INFO"},
                f"{rep['armature']}: wired {rep['total_constraints']} constraints "
                f"(roll={rep['roll_constraints']}, orbit={rep['orbit_constraints']}, "
                f"bend={rep['bend_constraints'] - rep['orbit_constraints']}, "
                f"corr={rep['corrective_constraints']})",
            )
            return {"FINISHED"}

    class SIXNG_OT_clear_helper_constraints(Operator):
        bl_idname = "sixng.clear_helper_constraints"
        bl_label = "Clear Helper Constraints"
        bl_description = "Remove all SixNG_* helper constraints and hidden mechanism bones from the active/selected armature"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context):
            try:
                rep = clear_helper_constraints()
            except Exception as exc:
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}
            self.report(
                {"INFO"},
                f"{rep['armature']}: removed {rep['removed_constraints']} SixNG constraints "
                f"and {rep['removed_mechanism_bones']} mechanism bones",
            )
            return {"FINISHED"}

    class SIXNG_PT_helper_constraints(Panel):
        bl_label = "Helper Constraints"
        bl_idname = "SIXNG_PT_helper_constraints"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "SixNG"

        def draw(self, context):
            layout = self.layout
            p = context.scene.sixng_helper_constraint_settings
            layout.prop(p, "enable_roll")
            layout.prop(p, "enable_bend")
            row = layout.row()
            row.enabled = p.enable_bend
            row.prop(p, "enable_gm_orbits")
            layout.prop(p, "enable_correctives")
            layout.separator()
            layout.operator("sixng.apply_helper_constraints", icon="CONSTRAINT_BONE")
            layout.operator("sixng.clear_helper_constraints", icon="X")

    return (
        SIXNGHelperConstraintSettings,
        SIXNG_OT_apply_helper_constraints,
        SIXNG_OT_clear_helper_constraints,
        SIXNG_PT_helper_constraints,
    )


def register() -> None:
    global _REGISTERED_CLASSES
    import bpy
    from bpy.props import PointerProperty

    unregister()
    classes = _define_ui_classes()
    for cls in classes:
        bpy.utils.register_class(cls)
    bpy.types.Scene.sixng_helper_constraint_settings = PointerProperty(type=classes[0])
    _REGISTERED_CLASSES = classes


def unregister() -> None:
    global _REGISTERED_CLASSES
    import bpy

    if hasattr(bpy.types.Scene, "sixng_helper_constraint_settings"):
        del bpy.types.Scene.sixng_helper_constraint_settings
    for cls in reversed(_REGISTERED_CLASSES):
        try:
            bpy.utils.unregister_class(cls)
        except Exception:
            pass
    _REGISTERED_CLASSES = ()


if __name__ == "__main__":
    if "--" in sys.argv:
        main(sys.argv[sys.argv.index("--") + 1 :])
    else:
        import bpy

        if not bpy.app.background:
            register()
            if ARGS:
                main(list(ARGS))
            else:
                print(
                    "[SixNG Helper Constraints] Registered 3D View sidebar panel "
                    "(press N -> SixNG -> Helper Constraints). Select an imported armature "
                    "or child mesh and click 'Apply Helper Constraints'."
                )
        else:
            main(list(ARGS))
