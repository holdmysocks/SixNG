"""Wire native Blender Pose Constraints onto SixNG helper bones (`RB_*`, `MH_*`, `GM_*`).

    blender --background --python scripts/blender_helper_constraints.py -- \\
        [model.glb] [--clear] [--no-roll] [--no-bend] [--save out.blend]

Works on SixNG character armatures exported with `--rig helpers`, `--rig clean`,
or `--rig native` (and armatures simplified in-scene by
`scripts/blender_simplify_armature.py`), across BOTH unmodified glTF-imported
bones (`BLENDER` bone direction, `+X` along limb) AND re-oriented armatures
(`TEMPERANCE` / `FORTUNE` / manual `+Y`-along-bone orientations).

Why this script exists:
- In-game, GTA VI drives `RB_*` (roll bones), `MH_*` (muscle/joint helpers),
  and `GM_*` (garment joint-volume helpers) at pose time using compiled `RIG0`
  `PoseDeformation` bytecode, which glTF cannot store natively.
- This script wires pure native Blender Pose Constraints (zero Python drivers,
  zero auto-run security popups, zero deform-bone reparenting, zero dependency
  cycles) so limb twist and joint bends deform smoothly out of the box:
  1. **`RB_*` roll chains** (`RB_{L,R}_Wrist01..03`, `RB_{L,R}_Shoulder01..03`,
     `RB_{L,R}_Thigh01..03`, `RB_{L,R}_ThighRoll`, `RB_{L,R}_Hip`, `RB_Neck_1`):
     dynamically detects each limb's actual longitudinal twist axis (`X`, `Y`,
     or `Z`) from rest-pose bone vectors + matching gimbal-safe Euler order
     (`XZY` for `X`, `YXZ` for `Y`, `ZYX` for `Z`), so wrist/shoulder/thigh
     roll isolates pure twist with zero bend bleed on unmodified AND
     re-oriented rigs.
  2. **Surface-offset joint-volume helpers** (`GM_*` & `MH_*` elbow, knee, and
     deltoid/shoulder helpers sitting 40-80 mm off the joint pivot):
     driven by hidden non-deform mechanism pivots (`use_deform = False`,
     prefixed `SixNG_`, placed in a hidden `SixNG_Mechanisms` bone collection)
     centered at each joint pivot doing exact quaternion half-angle slerp
     (`LOCAL_OWNER_ORIENT -> LOCAL`), plus rest-offset target children copied
     onto each helper via `COPY_TRANSFORMS (REPLACE, WORLD -> WORLD)`. Surface
     helpers orbit smoothly around the actual joint center instead of rotating
     in-place around their skin-surface heads, eliminating pinching/tearing.
  3. **Joint-centered `MH_*` helpers** (wrist volume swing on non-twist axes,
     buttock follow, finger knuckles, and 1:1 `MH_*_Toe` follow on `SKEL_*_Toe0`):
     direct quaternion `COPY_ROTATION` without extra mechanism bones.

All constraints and hidden mechanism bones created by this script are prefixed
with `SixNG_` so re-running is 100% idempotent and `Clear Helper Constraints`
cleanly removes all `SixNG_*` constraints, all `SixNG_*` mechanism bones, and
the `SixNG_Mechanisms` bone collection without touching user constraints or
deform bones.

Options:
    <model.glb>    Optional path to a SixNG character GLB. If omitted inside
                   Blender, operates on the active or selected SixNG armature
                   (or any child mesh bound to it).
    --clear        Remove all `SixNG_*` helper constraints and mechanism bones
                   from the target armature instead of applying them.
    --no-roll      Skip `RB_*` roll-bone twist constraints.
    --no-bend      Skip `MH_*` / `GM_*` joint-bend and orbit constraints.
    --save <path>  Save the resulting Blender scene as a `.blend` file.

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
MECHANISM_COLLECTION = "SixNG_Mechanisms"
_MAX_BLENDER_NAME = 63

Vec3 = tuple[float, float, float]
Axes3 = tuple[Vec3, Vec3, Vec3]


@dataclass(frozen=True)
class ConstraintSpec:
    """Pure-Python description of one direct native Blender Pose Constraint."""

    bone: str
    target: str
    kind: str  # "roll_twist" | "bend_follow" | "bend_swing"
    influence: float
    invert: bool = False
    axis: str = "X"  # longitudinal twist axis ("X" | "Y" | "Z")
    use_owner_orient: bool = False
    category: str = "bend"  # "roll" | "bend"
    name: str = ""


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
    """Pure-Python description of one surface-offset helper orbiting a joint pivot."""

    bone: str  # e.g. "GM_L01_L_Knee_CF"
    pivot_name: str  # e.g. "SixNG_PIVOT_L_Knee"
    target_name: str  # e.g. "SixNG_TGT_GM_L01_L_Knee_CF"
    driver: str  # e.g. "SKEL_L_Calf"
    constraint_name: str = f"{CONSTRAINT_PREFIX}Orbit_Half"


@dataclass(frozen=True)
class HelperRigPlan:
    """Complete pure-Python plan of direct constraints and joint-orbit mechanisms."""

    constraints: tuple[ConstraintSpec, ...]
    pivots: tuple[PivotSpec, ...]
    orbits: tuple[OrbitSpec, ...]


_FINGER_RE = re.compile(r"^MH_([LR])_Finger([0-4])([012])(.*)$")
_GM_SIDE_RE = re.compile(r"^GM_[A-Za-z0-9]+_([LR])_(.+)$")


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
        elif driver == f"SKEL_{side}_UpperArm":
            a = bone_heads.get(f"SKEL_{side}_UpperArm")
            b = bone_heads.get(f"SKEL_{side}_Forearm")
            if a is not None and b is not None:
                return _norm3(_sub3(b, a))
        elif driver == f"SKEL_{side}_Thigh":
            a = bone_heads.get(f"SKEL_{side}_Thigh")
            b = bone_heads.get(f"SKEL_{side}_Calf")
            if a is not None and b is not None:
                return _norm3(_sub3(b, a))

    if driver == "SKEL_Head":
        a = bone_heads.get("SKEL_Neck0")
        b = bone_heads.get("SKEL_Head")
        if a is not None and b is not None:
            return _norm3(_sub3(b, a))
    return None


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


def _match_orbit_joint(base: str) -> tuple[str, str] | None:
    """Return `(side, joint_kind)` (`'Elbow'|'Knee'|'Shoulder'`) for surface-offset helpers."""
    if base.startswith("GM_CULL_"):
        return None

    if base.startswith("GM_"):
        m_side = _GM_SIDE_RE.match(base)
        if not m_side:
            return None
        side, rest = m_side.group(1), m_side.group(2)
        if rest.startswith("Elbow"):
            return (side, "Elbow")
        if rest.startswith("Knee"):
            return (side, "Knee")
        if rest.startswith("Delt"):
            return (side, "Shoulder")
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
    if joint_kind == "Elbow":
        driver = f"SKEL_{side}_Forearm"
        preferred_parents = (f"RB_{side}_Shoulder03", f"SKEL_{side}_UpperArm")
    elif joint_kind == "Knee":
        driver = f"SKEL_{side}_Calf"
        preferred_parents = (f"RB_{side}_Thigh03", f"SKEL_{side}_Thigh")
    elif joint_kind == "Shoulder":
        driver = f"SKEL_{side}_UpperArm"
        preferred_parents = (f"SKEL_{side}_Clavicle",)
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
        influence=0.50,
    )


def _match_direct_bend(
    base: str,
    bone_name: str,
    bone_parents: dict[str, str | None],
) -> tuple[str, float, str] | None:
    """Return `(driver_bone, influence, kind)` for joint-centered `MH_*` helpers.

    Far-offset surface bones (pelvis ring, hip front/side, armpit, trap, high/mid toe)
    are intentionally skipped rather than rotated in-place around skin-surface heads.
    """
    if not base.startswith("MH_"):
        return None

    # Finger knuckle / bulge / top helpers (sitting directly on phalanges)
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

        # Joint-centered buttock follow (dist = 0 mm from SKEL_*_Thigh)
        if tail == "Butt":
            return (f"SKEL_{side}_Thigh", 0.40, "bend_follow")

        # Joint-centered wrist volume helpers (dist = 0 mm from SKEL_*_Hand):
        # When parented to RB_*_Wrist01 (which already carries 0.75 of Hand's twist),
        # copy only the two non-twist swing axes to avoid double-twisting the wrist.
        if tail.startswith("WristVolume"):
            if bone_parents.get(bone_name) == f"RB_{side}_Wrist01":
                return (f"SKEL_{side}_Hand", 0.50, "bend_swing")
            return (f"SKEL_{side}_Hand", 0.50, "bend_follow")
        if tail == "Wrist":
            return (f"SKEL_{side}_Hand", 0.50, "bend_follow")

        # Joint-centered main toe helper (dist = 0 mm, 100% boot-toe weight -> 1:1 follow)
        if tail == "Toe":
            return (f"SKEL_{side}_Toe0", 1.00, "bend_follow")

    return None


def _resolve_twist_axis_for_pair(
    owner: str,
    driver: str,
    bone_heads: dict[str, Vec3] | None,
    bone_axes: dict[str, Axes3] | None,
) -> tuple[str, bool, bool]:
    """Return `(axis, flip_sign, use_owner_orient)` for a twist/swing constraint pair.

    Defaults to `("X", False, False)` when geometry metadata is omitted (pure-hierarchy tests).
    """
    limb_dir = resolve_limb_direction(driver, bone_heads)
    if limb_dir is None or not bone_axes:
        return ("X", False, False)

    drv_axes = bone_axes.get(driver)
    own_axes = bone_axes.get(owner)
    if drv_axes is None and own_axes is None:
        return ("X", False, False)

    drv_axis, drv_sign = detect_twist_axis(drv_axes, limb_dir) if drv_axes is not None else ("X", 1)
    own_axis, own_sign = detect_twist_axis(own_axes, limb_dir) if own_axes is not None else (drv_axis, drv_sign)

    if drv_axis != own_axis:
        # Mixed-orientation rig (e.g. SKEL_* re-oriented to +Y while RB_* remained +X):
        # LOCAL_OWNER_ORIENT converts driver's local rotation into owner's rest frame.
        return (own_axis, False, True)
    return (own_axis, drv_sign != own_sign, False)


def plan_helper_rig(
    bone_parents: dict[str, str | None],
    *,
    bone_heads: dict[str, Vec3] | None = None,
    bone_axes: dict[str, Axes3] | None = None,
    enable_roll: bool = True,
    enable_bend: bool = True,
) -> HelperRigPlan:
    """Build a complete, cycle-free, deterministic plan of constraints and orbit pivots.

    Safe to call in pure Python without Blender. Guarantees:
    - Every referenced bone exists in `bone_parents`.
    - No direct or indirect dependency cycles (`bone != target` and `bone` is NEVER
      an ancestor of `target` or of its pivot's parent/driver).
    - Every constraint name and mechanism bone name starts with `SixNG_`.
    """
    if not bone_parents:
        return HelperRigPlan(constraints=(), pivots=(), orbits=())

    constraints: list[ConstraintSpec] = []
    pivots_by_key: dict[tuple[str, str], PivotSpec] = {}
    orbits: list[OrbitSpec] = []

    for bone_name in bone_parents:
        if bone_name.startswith(CONSTRAINT_PREFIX):
            continue
        base = strip_duplicate_suffix(bone_name)

        # 1. RB_* roll bones (dynamic longitudinal twist axis)
        if enable_roll and base.startswith("RB_"):
            rb_match = _match_rb_roll_spec(base)
            if rb_match is not None:
                driver, influence, base_invert = rb_match
                if (
                    driver in bone_parents
                    and driver != bone_name
                    and not _is_ancestor(bone_name, driver, bone_parents)
                ):
                    axis, flip_sign, use_owner_orient = _resolve_twist_axis_for_pair(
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
                        )
                    )
            continue

        if not enable_bend:
            continue

        # 2. Surface-offset elbow / knee / shoulder helpers -> joint-center orbit pivot
        orbit_joint = _match_orbit_joint(base)
        if orbit_joint is not None:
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
                axis, _flip, use_owner_orient = _resolve_twist_axis_for_pair(
                    bone_name, driver, bone_heads, bone_axes
                )
                cname = f"{CONSTRAINT_PREFIX}Bend_Swing"
            else:
                axis = "X"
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
                )
            )

    return HelperRigPlan(
        constraints=tuple(constraints),
        pivots=tuple(pivots_by_key.values()),
        orbits=tuple(orbits),
    )


def plan_helper_constraints(
    bone_parents: dict[str, str | None],
    *,
    bone_heads: dict[str, Vec3] | None = None,
    bone_axes: dict[str, Axes3] | None = None,
    enable_roll: bool = True,
    enable_bend: bool = True,
) -> list[ConstraintSpec]:
    """Return the direct `ConstraintSpec` list from `plan_helper_rig`."""
    return list(
        plan_helper_rig(
            bone_parents,
            bone_heads=bone_heads,
            bone_axes=bone_axes,
            enable_roll=enable_roll,
            enable_bend=enable_bend,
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
    """Remove all `SixNG_*` constraints and `SixNG_*` mechanism bones from `arm`."""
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
    """Instantiate one direct Blender `COPY_ROTATION` constraint matching `spec`."""
    c = pb.constraints.new("COPY_ROTATION")
    c.name = spec.name or f"{CONSTRAINT_PREFIX}Helper"
    c.target = arm
    c.subtarget = spec.target
    c.influence = spec.influence

    if spec.kind == "roll_twist":
        c.use_x = spec.axis == "X"
        c.use_y = spec.axis == "Y"
        c.use_z = spec.axis == "Z"
        c.invert_x = spec.invert if spec.axis == "X" else False
        c.invert_y = spec.invert if spec.axis == "Y" else False
        c.invert_z = spec.invert if spec.axis == "Z" else False
        c.euler_order = twist_euler_order(spec.axis)
        c.target_space = "LOCAL_OWNER_ORIENT" if spec.use_owner_orient else "LOCAL"
        c.owner_space = "LOCAL"
        c.mix_mode = "AFTER"
    elif spec.kind == "bend_follow":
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


def _build_orbit_mechanisms(
    arm,
    pivots: tuple[PivotSpec, ...],
    orbits: tuple[OrbitSpec, ...],
) -> tuple[int, int]:
    """Create hidden non-deform joint pivots + rest-offset targets and wire `COPY_TRANSFORMS`.

    Preserves 100% of native deform-bone hierarchy and native garment-shape poses
    (both rest translation/rotation and any non-unit `pb.scale` on `--rig clean`/`native`).
    Returns `(mechanism_bones_created, orbit_constraints_created)`.
    """
    import bpy

    if not pivots or not orbits:
        return 0, 0

    bpy.context.view_layer.update()

    # Snapshot exact posed joint centers and helper matrices/scales BEFORE Edit Mode.
    # On `--rig clean`/`native` (unbaked body-shape pose), a pivot's parent bone may have
    # a non-identity pose delta `S_par = P_par @ B_par^-1`. Pre-multiplying by `S_par^-1`
    # when placing edit bones ensures Pose Mode evaluates to `0.000 mm` rest-pose drift!
    pivot_edit_mats: dict[str, object] = {}
    pivot_parent_inv_delta: dict[str, object] = {}
    for p in pivots:
        pb_par = arm.pose.bones.get(p.parent)
        b_par = arm.data.bones.get(p.parent)
        if pb_par is not None and b_par is not None and abs(pb_par.matrix.determinant()) > 1e-12:
            inv_delta = b_par.matrix_local @ pb_par.matrix.inverted()
        else:
            from mathutils import Matrix

            inv_delta = Matrix.Identity(4)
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
        inv_delta = pivot_parent_inv_delta[o.pivot_name]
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
        tb.head = (0.0, 0.0, 0.0)
        tb.tail = (0.0, orbit_lens[o.bone], 0.0)
        tb.matrix = orbit_edit_mats[o.bone]
        created_mech_names.append(tb.name)

    bpy.ops.object.mode_set(mode="OBJECT")

    # Hide all mechanism bones in the dedicated `SixNG_Mechanisms` bone collection.
    mech_coll = _get_or_create_mechanism_collection(arm)
    for mname in created_mech_names:
        bone = arm.data.bones.get(mname)
        if bone is not None:
            bone.use_deform = False
            _assign_bone_to_mechanism_collection(arm, bone, mech_coll)

    # Wire half-angle quaternion slerp onto each joint-center pivot.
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

    # Preserve native non-unit pose scale on each target and wire COPY_TRANSFORMS onto helper.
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
) -> dict:
    """Apply native Blender Pose Constraints & joint-orbit pivots to `RB_*`, `MH_*`, and `GM_*`.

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

    mech_bones, orbit_count = _build_orbit_mechanisms(target_arm, plan.pivots, plan.orbits)
    bpy.context.view_layer.update()

    bend_total = direct_bend_count + orbit_count
    total = roll_count + bend_total
    report = {
        "armature": target_arm.name,
        "cleared_prior": cleared["removed_constraints"],
        "cleared_prior_mechanism_bones": cleared["removed_mechanism_bones"],
        "roll_constraints": roll_count,
        "bend_constraints": bend_total,
        "orbit_constraints": orbit_count,
        "pivot_bones": len(plan.pivots),
        "mechanism_bones": mech_bones,
        "total_constraints": total,
    }
    print(
        f"apply_helper_constraints: '{target_arm.name}' wired {total} helper constraints "
        f"(roll={roll_count}, orbit={orbit_count} via {len(plan.pivots)} pivots, "
        f"direct_bend={direct_bend_count}, mech_bones={mech_bones})"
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
                description="Wire auto-axis fractional twist constraints on RB_* wrist, shoulder, and thigh roll chains",
            ),
            "enable_bend": BoolProperty(
                name="Joint Helpers (MH_* / GM_*)",
                default=True,
                description="Wire joint-center orbit pivots on elbow/knee/shoulder GM/MH helpers plus wrist/finger/toe follow",
            ),
        }

    class SIXNG_OT_apply_helper_constraints(Operator):
        bl_idname = "sixng.apply_helper_constraints"
        bl_label = "Apply Helper Constraints"
        bl_description = "Wire native Blender Pose Constraints onto RB_*, MH_*, and GM_* helpers (select armature or any child mesh)"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context):
            p = context.scene.sixng_helper_constraint_settings
            try:
                rep = apply_helper_constraints(
                    enable_roll=p.enable_roll,
                    enable_bend=p.enable_bend,
                )
            except Exception as exc:
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}
            self.report(
                {"INFO"},
                f"{rep['armature']}: wired {rep['total_constraints']} constraints "
                f"(roll={rep['roll_constraints']}, orbit={rep['orbit_constraints']}, "
                f"bend={rep['bend_constraints'] - rep['orbit_constraints']})",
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
