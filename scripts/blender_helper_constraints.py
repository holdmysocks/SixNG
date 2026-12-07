"""Wire native Blender Pose Constraints onto SixNG helper bones (`RB_*`, `MH_*`, `GM_*`).

    blender --background --python scripts/blender_helper_constraints.py -- \\
        [model.glb] [--clear] [--no-roll] [--no-bend] [--save out.blend]

Works on SixNG character armatures exported with `--rig helpers`, `--rig clean`,
or `--rig native` (and armatures simplified in-scene by
`scripts/blender_simplify_armature.py`).

Why this script exists:
- In-game, GTA VI drives `RB_*` (roll bones), `MH_*` (muscle/joint helpers),
  and `GM_*` (garment joint-volume helpers) at pose time using compiled `RIG0`
  `PoseDeformation` bytecode, which glTF cannot store natively.
- This script wires pure native Blender Pose Constraints (zero Python drivers,
  zero auto-run security popups, zero bone reparenting, zero cyclic
  dependencies) so limb twist and joint bends deform smoothly out of the box:
  1. `RB_*` roll chains (`RB_{L,R}_Wrist01..03`, `RB_{L,R}_Shoulder01..03`,
     `RB_{L,R}_Thigh01..03`, `RB_{L,R}_ThighRoll`, `RB_{L,R}_Hip`, etc.):
     fractional LOCAL-space X-axis twist `COPY_ROTATION` (`XZY` Euler order to
     avoid hip/shoulder flexion gimbal lock). Because `GM_*_Thigh01`,
     `GM_*_ThighButt`, `GM_*_UpperArm01`, and `GM_*_Knee` are parented to
     `RB_*` roll bones, they automatically inherit smooth roll distribution.
  2. Joint-bend `MH_*` & `GM_*` helpers (elbows, knees, shoulders/deltoids,
     armpits, traps, hips/pelvis sides, wrists, fingers, toes):
     - Proximal-parented helpers use quaternion `COPY_ROTATION`
       (`LOCAL_OWNER_ORIENT` -> `LOCAL`, `AFTER`) for exact slerp half-angle
       blending across arbitrary 3D rotations regardless of helper roll.
     - Distal-parented hinge helpers (e.g. `GM_*_Elbow*`, `MH_*_ElbowLower`,
       `MH_*_Knee*`) use `COPY_ROTATION` in `CUSTOM` driver-bone space
       (`BEFORE`, inverted) so radially oriented `_CF`/`_CB`/`_O`/`_I` volume
       helpers rotate identically with zero gimbal flips or rest-pose drift.

All constraints created by this script are prefixed with `SixNG_` so re-running
is 100% idempotent and `Clear Helper Constraints` removes only SixNG constraints
without touching any user-authored constraints.

Options:
    <model.glb>    Optional path to a SixNG character GLB. If omitted inside
                   Blender, operates on the active or selected SixNG armature
                   (or any child mesh bound to it).
    --clear        Remove all `SixNG_*` helper constraints from the target
                   armature instead of applying them.
    --no-roll      Skip `RB_*` roll-bone twist constraints.
    --no-bend      Skip `MH_*` / `GM_*` joint-bend half-angle constraints.
    --save <path>  Save the resulting Blender scene as a `.blend` file.

Run from Blender's Scripting tab as well: leave `ARGS = []` and press Run Script
to register the `SixNG` 3D View sidebar panel (N -> SixNG -> Helper Constraints),
or set `ARGS` below (e.g. `["--clear"]`).
"""

from __future__ import annotations

from dataclasses import dataclass
import os
import re
import sys

# When run from Blender's Scripting tab: leave empty to register the SixNG N-panel,
# or set e.g. ["--no-bend"] / ["--clear"].
ARGS: list[str] = []

CONSTRAINT_PREFIX = "SixNG_"


@dataclass(frozen=True)
class ConstraintSpec:
    """Pure-Python description of one native Blender Pose Constraint to wire."""

    bone: str
    target: str
    kind: str  # "roll_twist" | "bend_follow" | "bend_counter" | "bend_swing_yz"
    influence: float
    invert: bool = False
    category: str = "bend"  # "roll" | "bend"
    name: str = ""


_FINGER_RE = re.compile(r"^MH_([LR])_Finger([0-4])([012])(.*)$")
_GM_SIDE_RE = re.compile(r"^GM_[A-Za-z0-9]+_([LR])_(.+)$")
_GM_CENTER_PELVIS_RE = re.compile(r"^GM_[A-Za-z0-9]+_C_Pelvis_([LR][FB]?)$")


def strip_duplicate_suffix(name: str) -> str:
    """Strip merged-part `.N` suffixes (e.g. `GM_U01_L_Elbow_CB.3` -> `GM_U01_L_Elbow_CB`)."""
    head, sep, tail = name.partition(".")
    if sep and tail.isdigit():
        return head
    return name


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


def _is_ancestor(
    maybe_ancestor: str,
    bone: str,
    bone_parents: dict[str, str | None],
) -> bool:
    """Return True if `maybe_ancestor` is an ancestor of `bone` (strictly above it)."""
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
    """Return `(driver_bone, influence, invert_x)` for an `RB_*` roll bone, or None.

    Weights are calibrated to the GTA VI RAGE limb positions verified in Blender:
    - `RB_{S}_Wrist01` sits nearest the wrist (t=0.865 -> 0.75 of Hand twist),
      `Wrist02` mid-forearm (t=0.577 -> 0.50), `Wrist03` near elbow (t=0.289 -> 0.25).
    - `RB_{S}_Shoulder01..03` sit along `SKEL_{S}_UpperArm` (t=0.00/0.33/0.67 ->
      counter-twist 0.75/0.50/0.25 of UpperArm X twist).
    - `RB_{S}_Hip`, `Thigh01..03`, `ThighRoll` sit along `SKEL_{S}_Thigh`
      (t=0.00/0.00/0.34/0.57/0.67 -> counter-twist 0.75/0.75/0.50/0.35/0.25).
    """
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


def _match_bend_driver(
    base: str,
    bone_name: str,
    bone_parents: dict[str, str | None],
) -> tuple[str, float, str | None] | None:
    """Return `(driver_bone, influence, forced_kind)` for an `MH_*` or `GM_*` helper.

    When `forced_kind` is None, the planner automatically selects `"bend_counter"`
    if `bone_name` is a descendant of `driver_bone` (distal-parented) and
    `"bend_follow"` otherwise (proximal-parented).
    """
    if base.startswith("GM_CULL_"):
        return None

    # 1. Garment joint-volume helpers (`GM_*`)
    if base.startswith("GM_"):
        m_side = _GM_SIDE_RE.match(base)
        if m_side:
            side, rest = m_side.group(1), m_side.group(2)
            if rest.startswith("Elbow"):
                return (f"SKEL_{side}_Forearm", 0.50, None)
            if rest.startswith("Knee"):
                return (f"SKEL_{side}_Calf", 0.50, None)
            if rest.startswith("Delt"):
                return (f"SKEL_{side}_UpperArm", 0.50, None)
            if rest.startswith("Armpit"):
                return (f"SKEL_{side}_UpperArm", 0.35, None)
            if rest.startswith("Trap"):
                return (f"SKEL_{side}_Clavicle", 0.50, None)
            return None

        m_pelvis = _GM_CENTER_PELVIS_RE.match(base)
        if m_pelvis:
            region = m_pelvis.group(1)
            side = "L" if region.startswith("L") else "R"
            return (f"SKEL_{side}_Thigh", 0.25, None)
        return None

    # 2. Muscle / joint corrective helpers (`MH_*`)
    if not base.startswith("MH_"):
        return None

    # Finger knuckle/bulge/top helpers
    m_finger = _FINGER_RE.match(base)
    if m_finger:
        side, digit, seg, suffix = m_finger.group(1), m_finger.group(2), m_finger.group(3), m_finger.group(4)
        if digit == "0" and seg == "0" and suffix == "":
            # MH_{S}_Finger00 is parented to Hand -> follows Finger00
            return (f"SKEL_{side}_Finger00", 0.50, None)
        if digit == "0" and seg == "1" and suffix in ("Bulge", "Top"):
            # Thumb MCP helpers parented to Finger00 or Hand -> follow Finger01 / Finger00
            if suffix == "Bulge":
                return (f"SKEL_{side}_Finger01", 0.50, None)
            return (f"SKEL_{side}_Finger00", 0.50, None)
        if seg == "0" and suffix in ("Bulge", "Top", "Stretch"):
            # Parented to Finger{d}0 -> half-follow Finger{d}1
            return (f"SKEL_{side}_Finger{digit}1", 0.50, None)
        if seg == "1" and suffix == "":
            # Parented to Finger{d}1 -> half-follow Finger{d}2
            return (f"SKEL_{side}_Finger{digit}2", 0.50, None)
        return None

    for side in ("L", "R"):
        prefix = f"MH_{side}_"
        if not base.startswith(prefix):
            continue
        tail = base[len(prefix) :]

        # Elbows
        if tail in ("Elbow", "ElbowUpper", "ElbowCrease", "ElbowLower", "OuterElbow", "InnerElbow"):
            return (f"SKEL_{side}_Forearm", 0.50, None)

        # Knees
        if tail in ("Knee", "KneeRear", "KneeCrease"):
            return (f"SKEL_{side}_Calf", 0.50, None)

        # Shoulders / Deltoid / Armpit / Trap
        if tail == "HumerusHead":
            return (f"SKEL_{side}_UpperArm", 0.50, None)
        if tail == "ArmPit":
            return (f"SKEL_{side}_UpperArm", 0.35, None)
        if tail in ("Trap", "TrapeziusLo"):
            return (f"SKEL_{side}_Clavicle", 0.50, None)

        # Hips / Butt
        if tail in ("HipFront", "HipSide", "Butt"):
            return (f"SKEL_{side}_Thigh", 0.40, None)

        # Wrists: MH_{S}_WristVolume* are parented to RB_{S}_Wrist01 which already
        # carries 0.75 of Hand's X twist, so copy Y/Z wrist bend only (no double-twist).
        if tail.startswith("WristVolume"):
            parent_name = bone_parents.get(bone_name)
            if parent_name == f"RB_{side}_Wrist01":
                return (f"SKEL_{side}_Hand", 0.50, "bend_swing_yz")
            return (f"SKEL_{side}_Hand", 0.50, None)
        if tail == "Wrist":
            return (f"SKEL_{side}_Hand", 0.50, None)

        # Toes
        if tail in ("Toe", "HiToe", "MidToe"):
            return (f"SKEL_{side}_Toe0", 0.50, None)

    return None


def plan_helper_constraints(
    bone_parents: dict[str, str | None],
    *,
    enable_roll: bool = True,
    enable_bend: bool = True,
) -> list[ConstraintSpec]:
    """Build a cycle-free, deterministic list of Pose Constraints for an armature.

    Safe to call in pure Python without Blender. Guarantees:
    - Every `target` exists in `bone_parents`.
    - `bone != target` and `bone` is NEVER an ancestor of `target` (acyclic DAG).
    - Every constraint name begins with `CONSTRAINT_PREFIX` (`SixNG_`).
    """
    specs: list[ConstraintSpec] = []
    if not bone_parents:
        return specs

    for bone_name in bone_parents:
        base = strip_duplicate_suffix(bone_name)

        if enable_roll and base.startswith("RB_"):
            rb_match = _match_rb_roll_spec(base)
            if rb_match is not None:
                driver, influence, invert_x = rb_match
                if (
                    driver in bone_parents
                    and driver != bone_name
                    and not _is_ancestor(bone_name, driver, bone_parents)
                ):
                    specs.append(
                        ConstraintSpec(
                            bone=bone_name,
                            target=driver,
                            kind="roll_twist",
                            influence=influence,
                            invert=invert_x,
                            category="roll",
                            name=f"{CONSTRAINT_PREFIX}Roll_Twist",
                        )
                    )
            continue

        if enable_bend and (base.startswith("MH_") or base.startswith("GM_")):
            bend_match = _match_bend_driver(base, bone_name, bone_parents)
            if bend_match is None:
                continue
            driver, influence, forced_kind = bend_match
            if (
                driver not in bone_parents
                or driver == bone_name
                or _is_ancestor(bone_name, driver, bone_parents)
            ):
                continue

            if forced_kind is not None:
                kind = forced_kind
                invert = False
                cname = f"{CONSTRAINT_PREFIX}Bend_SwingYZ"
            elif _is_ancestor(driver, bone_name, bone_parents):
                kind = "bend_counter"
                invert = True
                cname = f"{CONSTRAINT_PREFIX}Bend_CounterHalf"
            else:
                kind = "bend_follow"
                invert = False
                cname = f"{CONSTRAINT_PREFIX}Bend_Half"

            specs.append(
                ConstraintSpec(
                    bone=bone_name,
                    target=driver,
                    kind=kind,
                    influence=influence,
                    invert=invert,
                    category="bend",
                    name=cname,
                )
            )

    return specs


# ---------------------------------------------------------------------------
# Blender implementation (imported lazily so pure-Python tests run standalone)
# ---------------------------------------------------------------------------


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


def clear_helper_constraints(arm=None) -> dict:
    """Remove all `SixNG_*` constraints from `arm` (leaving user constraints intact)."""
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

    bpy.context.view_layer.update()
    report = {
        "armature": target_arm.name,
        "removed_constraints": removed,
        "bones_touched": bones_touched,
    }
    print(f"clear_helper_constraints: '{target_arm.name}' removed {removed} SixNG constraints from {bones_touched} bones")
    return report


def _create_blender_constraint(arm, pb, spec: ConstraintSpec) -> None:
    """Instantiate one Blender `COPY_ROTATION` constraint matching `spec`."""
    c = pb.constraints.new("COPY_ROTATION")
    c.name = spec.name or f"{CONSTRAINT_PREFIX}Helper"
    c.target = arm
    c.subtarget = spec.target
    c.influence = spec.influence

    if spec.kind == "roll_twist":
        c.use_x = True
        c.use_y = False
        c.use_z = False
        c.invert_x = spec.invert
        c.invert_y = False
        c.invert_z = False
        # XZY puts flexion (Y) outermost so hip/shoulder flexion to 90 deg avoids gimbal spikes.
        c.euler_order = "XZY"
        c.target_space = "LOCAL"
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
    elif spec.kind == "bend_counter":
        c.use_x = True
        c.use_y = True
        c.use_z = True
        c.invert_x = True
        c.invert_y = True
        c.invert_z = True
        c.euler_order = "XYZ"
        c.target_space = "LOCAL"
        c.owner_space = "CUSTOM"
        c.space_object = arm
        c.space_subtarget = spec.target
        c.mix_mode = "BEFORE"
    elif spec.kind == "bend_swing_yz":
        c.use_x = False
        c.use_y = True
        c.use_z = True
        c.invert_x = False
        c.invert_y = False
        c.invert_z = False
        c.euler_order = "XZY"
        c.target_space = "LOCAL"
        c.owner_space = "LOCAL"
        c.mix_mode = "AFTER"
    else:
        raise ValueError(f"unsupported constraint kind: {spec.kind!r}")


def apply_helper_constraints(
    arm=None,
    *,
    enable_roll: bool = True,
    enable_bend: bool = True,
) -> dict:
    """Apply native Blender Pose Constraints to `RB_*`, `MH_*`, and `GM_*` helpers.

    Idempotent: clears any prior `SixNG_*` constraints first, then wires fresh
    constraints onto all matching bones present on the armature.
    """
    import bpy

    target_arm = _find_target_armature(arm)
    cleared = clear_helper_constraints(target_arm)

    bone_parents = {
        b.name: (b.parent.name if b.parent is not None else None)
        for b in target_arm.data.bones
    }
    specs = plan_helper_constraints(
        bone_parents,
        enable_roll=enable_roll,
        enable_bend=enable_bend,
    )

    roll_count = 0
    bend_count = 0
    for spec in specs:
        pb = target_arm.pose.bones.get(spec.bone)
        if pb is None or spec.target not in target_arm.pose.bones:
            continue
        _create_blender_constraint(target_arm, pb, spec)
        if spec.category == "roll":
            roll_count += 1
        else:
            bend_count += 1

    bpy.context.view_layer.update()
    total = roll_count + bend_count
    report = {
        "armature": target_arm.name,
        "cleared_prior": cleared["removed_constraints"],
        "roll_constraints": roll_count,
        "bend_constraints": bend_count,
        "total_constraints": total,
    }
    print(
        f"apply_helper_constraints: '{target_arm.name}' wired {total} constraints "
        f"(roll={roll_count}, bend={bend_count})"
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
                description="Wire fractional twist constraints on RB_* wrist, shoulder, and thigh roll chains",
            ),
            "enable_bend": BoolProperty(
                name="Joint Helpers (MH_* / GM_*)",
                default=True,
                description="Wire half-angle bend constraints on elbow, knee, shoulder, hip, wrist, and finger helpers",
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
                f"(roll={rep['roll_constraints']}, bend={rep['bend_constraints']})",
            )
            return {"FINISHED"}

    class SIXNG_OT_clear_helper_constraints(Operator):
        bl_idname = "sixng.clear_helper_constraints"
        bl_label = "Clear Helper Constraints"
        bl_description = "Remove all SixNG_* helper constraints from the active/selected armature"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context):
            try:
                rep = clear_helper_constraints()
            except Exception as exc:
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}
            self.report(
                {"INFO"},
                f"{rep['armature']}: removed {rep['removed_constraints']} SixNG constraints",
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
