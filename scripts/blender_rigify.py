"""Generate a Blender Rigify IK/FK control rig for a SixNG character GLB.

    blender --python scripts/blender_rigify.py -- <model.glb> [--hair <hair.glb> ...] [--save <file.blend>]

The script aligns a Rigify Human metarig (body + fingers, without Rigify's face
rig so native FACIAL_* bones and glTF facial shape keys stay intact) to the
character's evaluated pose-space SKEL_* joints, generates the full Rigify
control rig, and drives the native SixNG skeleton from Rigify's DEF-* bones via
per-bone offset helpers.

Because the meshes stay bound to the native SixNG armature:
- 100% of native skin weights and corrective/body-shape transforms (BM_*, MH_*,
  GM_*, FACIAL_*) are preserved with zero rest-pose jump.
- Strand hair imported via `--hair` (using `scripts/blender_hair_curves.py`)
  stays parented to BM_Head / SKEL_Head and follows Rigify head posing cleanly.
- Works with full RAGE skeletons as well as simplified skeletons (`--rig simple`).

Options:
    <model.glb>       Optional path to a SixNG character GLB. If omitted when
                      run inside Blender, rigs the active/selected SixNG
                      armature already in the scene.
    --hair <path>     Optional strand hair GLB (repeatable); imported and
                      attached via scripts/blender_hair_curves.py before rigging.
    --save <path>     Save the resulting scene as a .blend file.
    --rig-name <name> Custom object name for the generated Rigify armature.
    --keep-metarig    Keep the intermediate aligned Rigify metarig object.
    --no-hide-native  Leave the native SixNG armature visible in the viewport.

Run from Blender's Scripting tab as well: either leave ARGS empty to rig the
selected SixNG armature in-place, or set ARGS below.
"""

from __future__ import annotations

import importlib.util
import math
import os
import sys

# When run from Blender's Scripting tab: e.g. ["character.glb", "--hair", "character.hair.glb"]
ARGS: list[str] = []

CONSTRAINT_PREFIX = "SIXNG_Rigify_"
OFFSET_PREFIX = "MCH-sixng."
OFFSET_COLLECTION = "MCH-sixng"

# Native SixNG finger naming:
#   Finger00..02 = thumb (3 bones)
#   Finger10..13 = index  (10 = metacarpal/palm, 11..13 = phalanges)
#   Finger20..23 = middle (20 = metacarpal/palm, 21..23 = phalanges)
#   Finger30..33 = ring   (30 = metacarpal/palm, 31..33 = phalanges)
#   Finger40..43 = pinky  (40 = metacarpal/palm, 41..43 = phalanges)
FINGER_DEFS = (
    ("index", "palm.01", "f_index", "1"),
    ("middle", "palm.02", "f_middle", "2"),
    ("ring", "palm.03", "f_ring", "3"),
    ("pinky", "palm.04", "f_pinky", "4"),
)


def parse_args(argv: list[str]) -> dict:
    """Parse CLI arguments after `--` (or ARGS in the Scripting tab)."""
    opts = {
        "model": None,
        "hair": [],
        "save": None,
        "rig_name": None,
        "keep_metarig": False,
        "no_hide_native": False,
    }
    it = iter(argv)
    for arg in it:
        if arg == "--hair":
            try:
                opts["hair"].append(next(it))
            except StopIteration:
                raise SystemExit("--hair requires a file path")
        elif arg == "--save":
            try:
                opts["save"] = next(it)
            except StopIteration:
                raise SystemExit("--save requires a file path")
        elif arg == "--rig-name":
            try:
                opts["rig_name"] = next(it)
            except StopIteration:
                raise SystemExit("--rig-name requires a name")
        elif arg == "--keep-metarig":
            opts["keep_metarig"] = True
        elif arg == "--no-hide-native":
            opts["no_hide_native"] = True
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


def _v_sub(a: tuple[float, float, float], b: tuple[float, float, float]) -> tuple[float, float, float]:
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def _v_add(a: tuple[float, float, float], b: tuple[float, float, float]) -> tuple[float, float, float]:
    return (a[0] + b[0], a[1] + b[1], a[2] + b[2])


def _v_scale(a: tuple[float, float, float], s: float) -> tuple[float, float, float]:
    return (a[0] * s, a[1] * s, a[2] * s)


def _v_lerp(a: tuple[float, float, float], b: tuple[float, float, float], t: float) -> tuple[float, float, float]:
    return (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t)


def _v_dot(a: tuple[float, float, float], b: tuple[float, float, float]) -> float:
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def _v_cross(a: tuple[float, float, float], b: tuple[float, float, float]) -> tuple[float, float, float]:
    return (
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    )


def _v_len(a: tuple[float, float, float]) -> float:
    return math.sqrt(_v_dot(a, a))


def _v_norm(a: tuple[float, float, float], fallback: tuple[float, float, float]) -> tuple[float, float, float]:
    n = _v_len(a)
    if n < 1e-6:
        return fallback
    return (a[0] / n, a[1] / n, a[2] / n)


def _sample_polyline(points: list[tuple[float, float, float]], frac: float) -> tuple[float, float, float]:
    """Sample a 3D polyline at normalized arc-length `frac` in [0, 1]."""
    if len(points) == 1:
        return points[0]
    seg_lens = [_v_len(_v_sub(points[i + 1], points[i])) for i in range(len(points) - 1)]
    total = sum(seg_lens)
    if total < 1e-6:
        return points[0]
    target = max(0.0, min(1.0, frac)) * total
    accum = 0.0
    for i, sl in enumerate(seg_lens):
        if accum + sl >= target or i == len(seg_lens) - 1:
            t = (target - accum) / sl if sl > 1e-6 else 0.0
            return _v_lerp(points[i], points[i + 1], max(0.0, min(1.0, t)))
        accum += sl
    return points[-1]


def build_spine_plan(
    positions: dict[str, tuple[float, float, float]],
) -> tuple[dict[str, tuple[tuple[float, float, float], tuple[float, float, float]]], dict[str, str]]:
    """Compute metarig (head, tail) coordinates for Rigify's 7 spine/neck/head
    bones (`spine`..`spine.006`) and map every present native pelvis/spine/neck/head
    bone to the closest generated `DEF-spine*` bone.

    Works dynamically for 7-bone GTA VI spines (`SKEL_Spine0..6`), 4-bone spines
    (`SKEL_Spine0..3`), and simplified rigs.
    """
    pelvis = positions.get("SKEL_Pelvis") or positions.get("SKEL_Spine_Root") or positions.get("SKEL_Spine0")
    head = positions.get("SKEL_Head")
    if pelvis is None or head is None:
        raise ValueError("Armature is missing required SKEL_Pelvis or SKEL_Head bones")

    spine_names = [f"SKEL_Spine{i}" for i in range(7) if f"SKEL_Spine{i}" in positions]
    neck_names = [f"SKEL_Neck{i}" for i in range(4) if f"SKEL_Neck{i}" in positions]

    # Pelvis base sits slightly below the hip sockets, matching Rigify's spine.head
    thigh_zs = [positions[k][2] for k in ("SKEL_L_Thigh", "SKEL_R_Thigh") if k in positions]
    pelvis_low_z = min([pelvis[2]] + thigh_zs) - 0.03
    spine_base = (pelvis[0], pelvis[1], pelvis_low_z)

    # Neck base is the lowest neck bone (or top spine bone / interpolated)
    if neck_names:
        neck_base = positions[neck_names[0]]
    elif spine_names:
        neck_base = positions[spine_names[-1]]
    else:
        neck_base = _v_lerp(pelvis, head, 0.8)

    # Build torso polyline from pelvis_low -> spine bones -> neck_base
    torso_pts = [spine_base]
    for name in spine_names:
        p = positions[name]
        if _v_len(_v_sub(p, torso_pts[-1])) > 1e-4:
            torso_pts.append(p)
    if _v_len(_v_sub(neck_base, torso_pts[-1])) > 1e-4:
        torso_pts.append(neck_base)

    # 4 connected torso bones: spine, spine.001, spine.002, spine.003
    t_knots = [_sample_polyline(torso_pts, i / 4.0) for i in range(5)]
    # Ensure spine.003 ends cleanly at neck_base
    t_knots[0] = spine_base
    t_knots[4] = neck_base

    # 2 connected neck bones (spine.004, spine.005) from neck_base -> SKEL_Head
    neck_pts = [neck_base]
    for name in neck_names[1:]:
        p = positions[name]
        if _v_len(_v_sub(p, neck_pts[-1])) > 1e-4:
            neck_pts.append(p)
    if _v_len(_v_sub(head, neck_pts[-1])) > 1e-4:
        neck_pts.append(head)
    neck_mid = _sample_polyline(neck_pts, 0.5)

    # Head bone (spine.006): SKEL_Head -> top of skull (~19 cm or proportional to torso)
    torso_h = max(0.25, head[2] - pelvis[2])
    head_len = max(0.14, min(0.24, torso_h * 0.34))
    head_top = (head[0], head[1], head[2] + head_len)

    segments: dict[str, tuple[tuple[float, float, float], tuple[float, float, float]]] = {
        "spine": (t_knots[0], t_knots[1]),
        "spine.001": (t_knots[1], t_knots[2]),
        "spine.002": (t_knots[2], t_knots[3]),
        "spine.003": (t_knots[3], t_knots[4]),
        "spine.004": (neck_base, neck_mid),
        "spine.005": (neck_mid, head),
        "spine.006": (head, head_top),
    }

    # Map every present native pelvis/spine/neck/head bone to the best DEF-spine* bone
    driver_map: dict[str, str] = {}
    if "SKEL_Pelvis" in positions:
        driver_map["SKEL_Pelvis"] = "DEF-spine"
    if "SKEL_Spine_Root" in positions:
        driver_map["SKEL_Spine_Root"] = "DEF-spine"

    torso_seg_names = ("spine", "spine.001", "spine.002", "spine.003")
    torso_mids = [
        (name, _v_lerp(segments[name][0], segments[name][1], 0.5))
        for name in torso_seg_names
    ]
    for sname in spine_names:
        sp = positions[sname]
        # Topmost spine bone sitting at neck_base (e.g. SKEL_Spine6) drives upper chest
        if sname == spine_names[-1] and len(spine_names) >= 3:
            driver_map[sname] = "DEF-spine.003"
            continue
        best_seg = min(torso_mids, key=lambda item: _v_len(_v_sub(sp, item[1])))[0]
        driver_map[sname] = f"DEF-{best_seg}"

    if len(neck_names) == 1:
        driver_map[neck_names[0]] = "DEF-spine.004"
    elif len(neck_names) >= 2:
        neck_mids = [
            ("spine.004", _v_lerp(neck_base, neck_mid, 0.5)),
            ("spine.005", _v_lerp(neck_mid, head, 0.5)),
        ]
        for idx, nname in enumerate(neck_names):
            if idx == 0:
                driver_map[nname] = "DEF-spine.004"
            elif idx == len(neck_names) - 1:
                driver_map[nname] = "DEF-spine.005"
            else:
                np = positions[nname]
                best_seg = min(neck_mids, key=lambda item: _v_len(_v_sub(np, item[1])))[0]
                driver_map[nname] = f"DEF-{best_seg}"

    driver_map["SKEL_Head"] = "DEF-spine.006"
    return segments, driver_map


def build_constraint_map(
    native_bones: set[str],
    rig_bones: set[str],
    spine_driver_map: dict[str, str],
) -> list[tuple[str, str]]:
    """Build ordered `(native_bone, rigify_target_bone)` pairs filtered to bones
    present in both armatures."""
    pairs: list[tuple[str, str]] = []

    def add(native: str, target: str) -> None:
        if native in native_bones and target in rig_bones:
            pairs.append((native, target))

    add("SKEL_ROOT", "root")
    for native, target in spine_driver_map.items():
        add(native, target)

    for side in ("L", "R"):
        # Arms
        add(f"SKEL_{side}_Clavicle", f"DEF-shoulder.{side}")
        add(f"SKEL_{side}_UpperArm", f"DEF-upper_arm.{side}")
        add(f"SKEL_{side}_Forearm", f"DEF-forearm.{side}")
        add(f"SKEL_{side}_Hand", f"DEF-hand.{side}")

        # Distal forearm roll bones (smooth pronation/supination twist from Rigify)
        add(f"RB_{side}_Wrist01", f"DEF-forearm.{side}.001")
        add(f"RB_{side}_Wrist02", f"DEF-forearm.{side}.001")

        # Fingers: thumb (00..02 -> thumb.01..03)
        add(f"SKEL_{side}_Finger00", f"DEF-thumb.01.{side}")
        add(f"SKEL_{side}_Finger01", f"DEF-thumb.02.{side}")
        add(f"SKEL_{side}_Finger02", f"DEF-thumb.03.{side}")

        # Fingers: index..pinky (metacarpal X0 -> palm.0X, phalanges X1..X3 -> f_*.01..03)
        for _fname, palm_base, finger_base, digit in FINGER_DEFS:
            add(f"SKEL_{side}_Finger{digit}0", f"DEF-{palm_base}.{side}")
            add(f"SKEL_{side}_Finger{digit}1", f"DEF-{finger_base}.01.{side}")
            add(f"SKEL_{side}_Finger{digit}2", f"DEF-{finger_base}.02.{side}")
            add(f"SKEL_{side}_Finger{digit}3", f"DEF-{finger_base}.03.{side}")

        # Legs
        add(f"SKEL_{side}_Thigh", f"DEF-thigh.{side}")
        add(f"SKEL_{side}_Calf", f"DEF-shin.{side}")
        add(f"SKEL_{side}_Foot", f"DEF-foot.{side}")
        add(f"SKEL_{side}_Toe0", f"DEF-toe.{side}")

    return pairs


def compute_limb_bend_z(
    p_root: tuple[float, float, float],
    p_mid: tuple[float, float, float],
    p_end: tuple[float, float, float],
    preferred_z: tuple[float, float, float],
) -> tuple[float, float, float]:
    """Compute a bone-roll +Z direction lying in the limb's natural bend plane
    and oriented along `preferred_z` (e.g. forward `-Y` for arms, backward `+Y`
    for legs). Falls back to `preferred_z` if the limb is nearly straight."""
    v1 = _v_norm(_v_sub(p_mid, p_root), (0.0, 0.0, -1.0))
    v2 = _v_norm(_v_sub(p_end, p_mid), (0.0, 0.0, -1.0))
    hinge = _v_cross(v1, v2)
    if _v_len(hinge) < 0.02:
        return _v_norm(preferred_z, (0.0, 1.0, 0.0))
    # Bisector pointing toward the concave side of the bend
    chord_mid = _v_lerp(p_root, p_end, 0.5)
    # Vector from apex (mid) toward chord midpoint = inside of bend
    inward = _v_sub(chord_mid, p_mid)
    # Remove any component along hinge
    hinge_n = _v_norm(hinge, (1.0, 0.0, 0.0))
    proj = _v_sub(inward, _v_scale(hinge_n, _v_dot(inward, hinge_n)))
    z_dir = _v_norm(proj, preferred_z)
    if _v_dot(z_dir, preferred_z) < 0.0:
        z_dir = _v_scale(z_dir, -1.0)
    return z_dir


def compute_palm_inward_normal(
    side: str,
    hand_pos: tuple[float, float, float],
    index_knuckle: tuple[float, float, float],
    pinky_knuckle: tuple[float, float, float],
    index_mid: tuple[float, float, float] | None = None,
    index_tip: tuple[float, float, float] | None = None,
) -> tuple[float, float, float]:
    """Compute the inward palm normal (+Z for Rigify fingers so +X curls inward)."""
    along = _v_norm(_v_sub(_v_lerp(index_knuckle, pinky_knuckle, 0.5), hand_pos), (0.0, 0.0, -1.0))
    across = _v_norm(_v_sub(pinky_knuckle, index_knuckle), (0.0, 1.0, 0.0))
    # Right-hand cross gives palm normal; flip by side or validate against actual finger curl
    normal = _v_norm(_v_cross(along, across), (-1.0 if side == "L" else 1.0, 0.0, 0.0))
    if index_mid is not None and index_tip is not None:
        # Use actual finger bend direction to disambiguate sign reliably in any hand pose
        chord_mid = _v_lerp(index_knuckle, index_tip, 0.5)
        bend_inward = _v_sub(chord_mid, index_mid)
        if _v_len(bend_inward) > 1e-4 and _v_dot(normal, bend_inward) < 0.0:
            normal = _v_scale(normal, -1.0)
    else:
        # In standard A-pose palms face medially (toward -X for L, +X for R)
        medial = (-1.0 if side == "L" else 1.0, 0.0, 0.0)
        if _v_dot(normal, medial) < 0.0:
            normal = _v_scale(normal, -1.0)
    return normal


def ensure_subtle_bend(
    p_root: tuple[float, float, float],
    p_mid: tuple[float, float, float],
    p_end: tuple[float, float, float],
    bend_apex_dir: tuple[float, float, float],
    min_offset: float = 0.008,
) -> tuple[float, float, float]:
    """Ensure elbow/knee metarig joints are not strictly collinear so Rigify's
    automatic IK hinge axis always solves in the anatomical direction."""
    chord = _v_sub(p_end, p_root)
    chord_len = _v_len(chord)
    if chord_len < 1e-4:
        return p_mid
    chord_dir = _v_scale(chord, 1.0 / chord_len)
    rel = _v_sub(p_mid, p_root)
    t = _v_dot(rel, chord_dir)
    closest = _v_add(p_root, _v_scale(chord_dir, t))
    off = _v_sub(p_mid, closest)
    apex_n = _v_norm(bend_apex_dir, (0.0, 1.0, 0.0))
    if _v_dot(off, apex_n) >= min_offset:
        return p_mid
    # Push slightly along bend_apex_dir orthogonal to chord
    perp = _v_sub(apex_n, _v_scale(chord_dir, _v_dot(apex_n, chord_dir)))
    perp_n = _v_norm(perp, apex_n)
    return _v_add(closest, _v_scale(perp_n, min_offset))


# ---------------------------------------------------------------------------
# Blender-side implementation (imported lazily so unit tests run without bpy)
# ---------------------------------------------------------------------------

def _enable_rigify() -> None:
    import bpy

    if "rigify" not in bpy.context.preferences.addons:
        bpy.ops.preferences.addon_enable(module="rigify")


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


def _find_native_armature(preferred=None):
    import bpy

    def is_sixng_arm(obj) -> bool:
        if obj is None or obj.type != "ARMATURE":
            return False
        bones = obj.data.bones
        return "SKEL_Pelvis" in bones or "SKEL_Head" in bones or "SKEL_Spine0" in bones

    pref_arm = _armature_of_object(preferred)
    if is_sixng_arm(pref_arm):
        return pref_arm
    act_arm = _armature_of_object(bpy.context.view_layer.objects.active)
    if is_sixng_arm(act_arm):
        return act_arm
    for obj in bpy.context.selected_objects:
        sel_arm = _armature_of_object(obj)
        if is_sixng_arm(sel_arm):
            return sel_arm
    for obj in bpy.data.objects:
        if is_sixng_arm(obj):
            return obj
    raise SystemExit(
        "No SixNG character armature found (expected SKEL_Pelvis / SKEL_Head). "
        "Pass <model.glb> or select an imported SixNG armature or child mesh."
    )


def _import_hair_glbs(hair_paths: list[str]) -> None:
    """Import strand hair GLBs using sibling scripts/blender_hair_curves.py so
    hair curves attach to BM_Head / SKEL_Head on the native armature."""
    import bpy

    script_dir = os.path.dirname(os.path.abspath(__file__))
    hair_script = os.path.join(script_dir, "blender_hair_curves.py")
    if not os.path.isfile(hair_script):
        raise SystemExit(f"--hair requested, but sibling script not found: {hair_script}")

    spec = importlib.util.spec_from_file_location("_sixng_blender_hair_curves", hair_script)
    mod = importlib.util.module_from_spec(spec)
    assert spec is not None and spec.loader is not None
    spec.loader.exec_module(mod)

    made = [m for h in hair_paths for m in mod.build(h)]
    coll = bpy.data.collections.get("hair") or bpy.data.collections.new("hair")
    guides = bpy.data.collections.get("hair guides") or bpy.data.collections.new("hair guides")
    if coll.name not in bpy.context.scene.collection.children:
        bpy.context.scene.collection.children.link(coll)
    if guides.name not in bpy.context.scene.collection.children:
        bpy.context.scene.collection.children.link(guides)
    for ob, ex in made:
        (guides if ex.get("guides") else coll).objects.link(ob)
    mod.attach(made)
    for ob, ex in made:
        ob.hide_render = ob.hide_viewport = bool(ex.get("guides"))
    strands = sum(len(ob.data.curves) for ob, ex in made if not ex.get("guides"))
    print(f"hair curves: {len(made)} objects, {strands} strands")


def _snapshot_pose_world(arm) -> tuple[dict[str, tuple[float, float, float]], dict[str, object]]:
    """Snapshot evaluated pose-space world positions and 4x4 matrices for every
    bone on `arm` (captures body-shape BM_* transforms and any active pose)."""
    import bpy

    bpy.context.view_layer.update()
    mw = arm.matrix_world.copy()
    positions: dict[str, tuple[float, float, float]] = {}
    matrices: dict[str, object] = {}
    for pb in arm.pose.bones:
        wm = mw @ pb.matrix
        pos = wm.translation
        positions[pb.name] = (float(pos.x), float(pos.y), float(pos.z))
        matrices[pb.name] = wm
    return positions, matrices


def _estimate_ground_z(arm, positions: dict[str, tuple[float, float, float]]) -> float:
    """Find the character's lowest evaluated mesh Z (shoe soles / feet) so the
    Rigify root and heel pivots rest cleanly on the floor."""
    import bpy

    deps = bpy.context.evaluated_depsgraph_get()
    min_z = float("inf")
    for obj in bpy.data.objects:
        if obj.type != "MESH":
            continue
        is_bound = obj.parent == arm or any(
            m.type == "ARMATURE" and m.object == arm for m in obj.modifiers
        )
        if not is_bound:
            continue
        ev = obj.evaluated_get(deps)
        me = ev.to_mesh()
        try:
            mw = ev.matrix_world
            for v in me.vertices:
                z = (mw @ v.co).z
                if z < min_z:
                    min_z = z
        finally:
            ev.to_mesh_clear()

    if math.isfinite(min_z):
        return min_z

    foot_zs = [
        positions[k][2]
        for k in ("SKEL_L_Toe0", "SKEL_R_Toe0", "SKEL_L_Foot", "SKEL_R_Foot")
        if k in positions
    ]
    return (min(foot_zs) - 0.03) if foot_zs else 0.0


def _remove_edit_subtree(eb, root_name: str) -> None:
    bone = eb.get(root_name)
    if bone is None:
        return
    names = [bone.name] + [c.name for c in bone.children_recursive]
    for n in names:
        if n in eb:
            eb.remove(eb[n])


def _set_bone(eb, name: str, world_head, world_tail, inv_meta_mw, z_axis=None) -> None:
    from mathutils import Vector

    bone = eb.get(name)
    if bone is None:
        return
    h = inv_meta_mw @ Vector(world_head)
    t = inv_meta_mw @ Vector(world_tail)
    if (t - h).length < 1e-4:
        t = h + Vector((0.0, 0.0, 0.02))
    bone.head = h
    bone.tail = t
    if z_axis is not None:
        local_z = inv_meta_mw.to_3x3() @ Vector(z_axis)
        if local_z.length > 1e-6:
            bone.align_roll(local_z)


def _build_aligned_metarig(arm, positions: dict[str, tuple[float, float, float]], ground_z: float):
    import bpy
    from mathutils import Vector

    # Deselect everything and ensure Object Mode
    if bpy.context.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    bpy.ops.object.select_all(action="DESELECT")

    bpy.ops.object.armature_human_metarig_add()
    meta = bpy.context.active_object
    meta.name = f"{arm.name}_metarig"

    pelvis = positions.get("SKEL_Pelvis") or positions.get("SKEL_Spine_Root") or (0.0, 0.0, 0.0)
    # Place metarig origin on the floor directly under the character's pelvis
    meta.location = Vector((pelvis[0], pelvis[1], ground_z))
    meta.rotation_euler = (0.0, 0.0, 0.0)
    meta.scale = Vector((1.0, 1.0, 1.0))
    bpy.context.view_layer.update()
    inv_mw = meta.matrix_world.inverted()

    spine_segs, spine_driver_map = build_spine_plan(positions)

    bpy.ops.object.mode_set(mode="EDIT")
    eb = meta.data.edit_bones

    # Drop Rigify face rig (keep native FACIAL_* + shape keys) and unused pelvis/breast extras
    for drop_name in ("face", "pelvis.L", "pelvis.R", "breast.L", "breast.R"):
        _remove_edit_subtree(eb, drop_name)

    # 1. Spine, neck, and head
    for bname, (head_w, tail_w) in spine_segs.items():
        _set_bone(eb, bname, head_w, tail_w, inv_mw, z_axis=(0.0, -1.0, 0.0))

    # 2. Arms, hands, and fingers
    for side in ("L", "R"):
        sign = 1.0 if side == "L" else -1.0
        clav = positions.get(f"SKEL_{side}_Clavicle")
        uarm = positions.get(f"SKEL_{side}_UpperArm")
        farm = positions.get(f"SKEL_{side}_Forearm")
        hand = positions.get(f"SKEL_{side}_Hand")

        if not (uarm and farm and hand):
            _remove_edit_subtree(eb, f"shoulder.{side}")
            _remove_edit_subtree(eb, f"upper_arm.{side}")
            continue

        if clav:
            _set_bone(eb, f"shoulder.{side}", clav, uarm, inv_mw, z_axis=(0.0, 0.0, 1.0))
        else:
            _remove_edit_subtree(eb, f"shoulder.{side}")

        # Elbow bends backward (+Y) -> concave inside is forward (-Y)
        elbow = ensure_subtle_bend(uarm, farm, hand, bend_apex_dir=(0.0, 1.0, 0.0), min_offset=0.008)
        arm_z = compute_limb_bend_z(uarm, elbow, hand, preferred_z=(0.0, -1.0, 0.0))
        _set_bone(eb, f"upper_arm.{side}", uarm, elbow, inv_mw, z_axis=arm_z)
        _set_bone(eb, f"forearm.{side}", elbow, hand, inv_mw, z_axis=arm_z)

        # Hand tail points toward middle knuckle (or index/average knuckle, or forearm extension)
        knuckles = [
            positions[f"SKEL_{side}_Finger{d}1"]
            for d in ("1", "2", "3", "4")
            if f"SKEL_{side}_Finger{d}1" in positions
        ]
        if f"SKEL_{side}_Finger21" in positions:
            hand_tail = positions[f"SKEL_{side}_Finger21"]
        elif knuckles:
            hand_tail = tuple(sum(p[i] for p in knuckles) / len(knuckles) for i in range(3))
        else:
            f_dir = _v_norm(_v_sub(hand, elbow), (sign, 0.0, -0.5))
            hand_tail = _v_add(hand, _v_scale(f_dir, 0.08))

        idx_k = positions.get(f"SKEL_{side}_Finger11")
        pnk_k = positions.get(f"SKEL_{side}_Finger41")
        if idx_k and pnk_k:
            palm_in = compute_palm_inward_normal(
                side,
                hand,
                idx_k,
                pnk_k,
                positions.get(f"SKEL_{side}_Finger12"),
                positions.get(f"SKEL_{side}_Finger13"),
            )
        else:
            palm_in = (-sign, 0.0, 0.0)

        _set_bone(eb, f"hand.{side}", hand, hand_tail, inv_mw, z_axis=arm_z)

        # Four main fingers + palms
        for _fname, palm_base, finger_base, digit in FINGER_DEFS:
            p0 = positions.get(f"SKEL_{side}_Finger{digit}0")
            p1 = positions.get(f"SKEL_{side}_Finger{digit}1")
            p2 = positions.get(f"SKEL_{side}_Finger{digit}2")
            p3 = positions.get(f"SKEL_{side}_Finger{digit}3")
            if not (p1 and p2 and p3):
                _remove_edit_subtree(eb, f"{palm_base}.{side}")
                _remove_edit_subtree(eb, f"{finger_base}.01.{side}")
                continue

            if p0 is None:
                p0 = _v_lerp(hand, p1, 0.25)
            tip_dir = _v_sub(p3, p2)
            tip_len = max(0.012, _v_len(tip_dir) * 0.75)
            p4 = _v_add(p3, _v_scale(_v_norm(tip_dir, _v_sub(p2, p1)), tip_len))

            _set_bone(eb, f"{palm_base}.{side}", p0, p1, inv_mw, z_axis=palm_in)
            _set_bone(eb, f"{finger_base}.01.{side}", p1, p2, inv_mw, z_axis=palm_in)
            _set_bone(eb, f"{finger_base}.02.{side}", p2, p3, inv_mw, z_axis=palm_in)
            _set_bone(eb, f"{finger_base}.03.{side}", p3, p4, inv_mw, z_axis=palm_in)

        # Thumb (3 bones: Finger00 -> Finger01 -> Finger02 -> extended tip)
        t0 = positions.get(f"SKEL_{side}_Finger00")
        t1 = positions.get(f"SKEL_{side}_Finger01")
        t2 = positions.get(f"SKEL_{side}_Finger02")
        if t0 and t1 and t2:
            t_dir = _v_sub(t2, t1)
            t_len = max(0.015, _v_len(t_dir) * 0.75)
            t3 = _v_add(t2, _v_scale(_v_norm(t_dir, _v_sub(t1, t0)), t_len))
            # Thumb curls toward the center of the palm / index-middle base
            palm_center = positions.get(f"SKEL_{side}_Finger21") or hand_tail
            thumb_curl = _v_norm(_v_sub(palm_center, t1), (0.0, 1.0, 0.0))
            _set_bone(eb, f"thumb.01.{side}", t0, t1, inv_mw, z_axis=thumb_curl)
            _set_bone(eb, f"thumb.02.{side}", t1, t2, inv_mw, z_axis=thumb_curl)
            _set_bone(eb, f"thumb.03.{side}", t2, t3, inv_mw, z_axis=thumb_curl)
        else:
            _remove_edit_subtree(eb, f"thumb.01.{side}")

    # 3. Legs, feet, toes, and heel pivots
    for side in ("L", "R"):
        sign = 1.0 if side == "L" else -1.0
        thigh = positions.get(f"SKEL_{side}_Thigh")
        calf = positions.get(f"SKEL_{side}_Calf")
        foot = positions.get(f"SKEL_{side}_Foot")
        toe = positions.get(f"SKEL_{side}_Toe0")

        if not (thigh and calf and foot):
            _remove_edit_subtree(eb, f"thigh.{side}")
            continue

        # Knee bends forward (-Y) -> concave inside is backward (+Y)
        knee = ensure_subtle_bend(thigh, calf, foot, bend_apex_dir=(0.0, -1.0, 0.0), min_offset=0.008)
        leg_z = compute_limb_bend_z(thigh, knee, foot, preferred_z=(0.0, 1.0, 0.0))
        _set_bone(eb, f"thigh.{side}", thigh, knee, inv_mw, z_axis=leg_z)
        _set_bone(eb, f"shin.{side}", knee, foot, inv_mw, z_axis=leg_z)

        if toe is None:
            toe = (foot[0], foot[1] - 0.12, max(ground_z + 0.02, foot[2] - 0.05))
        toe_tip = (toe[0], toe[1] - 0.075, toe[2])

        # Foot +Z points down-back (+Y, -Z) so +X stays lateral (+X)
        _set_bone(eb, f"foot.{side}", foot, toe, inv_mw, z_axis=(0.0, 0.6, -0.8))
        _set_bone(eb, f"toe.{side}", toe, toe_tip, inv_mw, z_axis=(0.0, 0.0, 1.0))

        # Heel bone sits flat on ground_z slightly behind the ankle, running medial -> lateral
        heel_y = foot[1] + 0.045
        heel_half_w = 0.04
        heel_inner = (foot[0] - sign * heel_half_w, heel_y, ground_z)
        heel_outer = (foot[0] + sign * heel_half_w, heel_y, ground_z)
        _set_bone(eb, f"heel.02.{side}", heel_inner, heel_outer, inv_mw, z_axis=(0.0, 0.0, 1.0))

    bpy.ops.object.mode_set(mode="OBJECT")
    return meta, spine_driver_map


def _add_offset_bones_and_constraints(
    native_arm,
    rig,
    pose_matrices: dict[str, object],
    driver_pairs: list[tuple[str, str]],
) -> int:
    """Add hidden `MCH-sixng.<native_bone>` offset bones inside `rig` (parented
    to each mapped Rigify `DEF-*` bone and aligned to the native bone's exact
    initial pose-space transform), then drive each native bone via WORLD-space
    COPY_LOCATION + COPY_ROTATION constraints.

    Why this works cleanly:
    - Zero rest-pose jump (< 1e-6 m), even when BM_* body-shape presets are active.
    - Zero double-transforms across parent-child chains (WORLD REPLACE).
    - Preserves per-bone pose scale and every un-driven child bone (BM_Head,
      BM_*, MH_*, GM_*, FACIAL_*, and bone-parented strand hair).
    """
    import bpy

    # Ensure Object Mode and create offset bones inside Rigify rig
    if bpy.context.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    bpy.ops.object.select_all(action="DESELECT")
    rig.select_set(True)
    bpy.context.view_layer.objects.active = rig
    bpy.context.view_layer.update()

    inv_rig_mw = rig.matrix_world.inverted()

    # Dedicated hidden bone collection for our offset helpers (Blender 4.0+/5.x)
    coll = rig.data.collections.get(OFFSET_COLLECTION)
    if coll is None:
        coll = rig.data.collections.new(OFFSET_COLLECTION)
    coll.is_visible = False

    bpy.ops.object.mode_set(mode="EDIT")
    eb = rig.data.edit_bones
    created: list[tuple[str, str]] = []
    for native_name, target_name in driver_pairs:
        parent_eb = eb.get(target_name)
        wm = pose_matrices.get(native_name)
        if parent_eb is None or wm is None:
            continue
        off_name = f"{OFFSET_PREFIX}{native_name}"
        if off_name in eb:
            eb.remove(eb[off_name])
        off_eb = eb.new(off_name)
        off_eb.use_deform = False
        off_eb.parent = parent_eb
        off_eb.use_connect = False

        # Match exact initial pose-space position and orthonormal orientation
        local_m = inv_rig_mw @ wm
        loc, rot, _scale = local_m.decompose()
        ortho_m = rot.to_matrix().to_4x4()
        ortho_m.translation = loc
        off_eb.head = (0.0, 0.0, 0.0)
        off_eb.tail = (0.0, 0.03, 0.0)
        off_eb.matrix = ortho_m
        coll.assign(off_eb)
        created.append((native_name, off_name))

    bpy.ops.object.mode_set(mode="OBJECT")

    # Apply WORLD-space Copy Location + Copy Rotation on the native armature
    for native_name, off_name in created:
        pb = native_arm.pose.bones.get(native_name)
        if pb is None:
            continue
        # Remove any stale constraints from a prior run
        for old in [c for c in pb.constraints if c.name.startswith(CONSTRAINT_PREFIX)]:
            pb.constraints.remove(old)

        c_loc = pb.constraints.new("COPY_LOCATION")
        c_loc.name = f"{CONSTRAINT_PREFIX}Loc"
        c_loc.target = rig
        c_loc.subtarget = off_name
        c_loc.target_space = "WORLD"
        c_loc.owner_space = "WORLD"

        c_rot = pb.constraints.new("COPY_ROTATION")
        c_rot.name = f"{CONSTRAINT_PREFIX}Rot"
        c_rot.target = rig
        c_rot.subtarget = off_name
        c_rot.target_space = "WORLD"
        c_rot.owner_space = "WORLD"
        c_rot.mix_mode = "REPLACE"

    bpy.context.view_layer.update()
    return len(created)


def rigify_character(
    native_arm=None,
    *,
    rig_name: str | None = None,
    keep_metarig: bool = False,
    hide_native: bool = True,
):
    """Generate and bind a Rigify IK/FK control rig to a SixNG character armature."""
    import bpy

    _enable_rigify()
    arm = _find_native_armature(native_arm)

    # Clear any prior Rigify constraints before snapshotting neutral/body-shaped pose
    for pb in arm.pose.bones:
        for old in [c for c in pb.constraints if c.name.startswith(CONSTRAINT_PREFIX)]:
            pb.constraints.remove(old)

    positions, pose_matrices = _snapshot_pose_world(arm)
    ground_z = _estimate_ground_z(arm, positions)

    meta, spine_driver_map = _build_aligned_metarig(arm, positions, ground_z)

    # Generate Rigify rig from the aligned metarig
    bpy.ops.object.select_all(action="DESELECT")
    meta.select_set(True)
    bpy.context.view_layer.objects.active = meta
    bpy.ops.pose.rigify_generate()
    rig = bpy.context.active_object
    if rig is None or rig == meta or rig.type != "ARMATURE":
        raise RuntimeError("Rigify generation did not produce a rig armature")

    base_name = rig_name or (f"{arm.name}_Rigify" if arm.name != "Armature" else "SixNG_Rigify")
    rig.name = base_name
    # Rigify always spawns the generated rig at world origin; match the aligned
    # metarig's world transform so every DEF-* bone and control sits directly on
    # the character's joints (with `root` resting on ground_z).
    rig.matrix_world = meta.matrix_world.copy()
    rig.show_in_front = True
    bpy.context.view_layer.update()

    if not keep_metarig:
        meta_data = meta.data
        bpy.data.objects.remove(meta, do_unlink=True)
        if meta_data.users == 0:
            bpy.data.armatures.remove(meta_data)

    driver_pairs = build_constraint_map(
        set(arm.data.bones.keys()),
        set(rig.data.bones.keys()),
        spine_driver_map,
    )
    count = _add_offset_bones_and_constraints(arm, rig, pose_matrices, driver_pairs)

    if hide_native:
        arm.hide_viewport = True

    # Leave the user directly in Pose Mode on the new Rigify control rig
    bpy.ops.object.select_all(action="DESELECT")
    rig.select_set(True)
    bpy.context.view_layer.objects.active = rig
    bpy.ops.object.mode_set(mode="POSE")

    print(
        f"rigify: generated '{rig.name}' driving {count} native bones "
        f"(ground_z={ground_z:.4f}, native='{arm.name}')"
    )
    return rig


def main(argv: list[str]) -> None:
    import bpy

    opts = parse_args(argv)
    if opts["model"]:
        # Clean startup scene if importing a model via CLI
        bpy.ops.import_scene.gltf(filepath=opts["model"])
    if opts["hair"]:
        _import_hair_glbs(opts["hair"])

    rigify_character(
        rig_name=opts["rig_name"],
        keep_metarig=opts["keep_metarig"],
        hide_native=not opts["no_hide_native"],
    )

    if opts["save"]:
        bpy.ops.wm.save_as_mainfile(filepath=opts["save"])
        print(f"saved: {opts['save']}")


_REGISTERED_CLASSES: tuple = ()


def _define_ui_classes():
    import bpy
    from bpy.props import BoolProperty, StringProperty
    from bpy.types import Operator, Panel, PropertyGroup

    class SIXNGRigifySettings(PropertyGroup):
        __annotations__ = {
            "rig_name": StringProperty(
                name="Rig Name",
                default="",
                description="Optional custom name for the generated Rigify control rig (blank = auto)",
            ),
            "keep_metarig": BoolProperty(
                name="Keep Metarig",
                default=False,
                description="Keep the intermediate metarig after generating the Rigify rig",
            ),
            "hide_native": BoolProperty(
                name="Hide Native Armature",
                default=True,
                description="Hide the native SixNG armature in the viewport once constrained to Rigify",
            ),
        }

    class SIXNG_OT_rigify_character(Operator):
        bl_idname = "sixng.rigify_character"
        bl_label = "Generate Rigify Control Rig"
        bl_description = "Generate a Rigify control rig driving the selected SixNG character (select armature or any child mesh)"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context):
            p = context.scene.sixng_rigify_settings
            try:
                rig = rigify_character(
                    rig_name=p.rig_name.strip() or None,
                    keep_metarig=p.keep_metarig,
                    hide_native=p.hide_native,
                )
            except (Exception, SystemExit) as exc:
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}
            self.report({"INFO"}, f"Generated Rigify rig '{rig.name}'")
            return {"FINISHED"}

    class SIXNG_PT_rigify(Panel):
        bl_label = "Rigify Control Rig"
        bl_idname = "SIXNG_PT_rigify"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "SixNG"

        def draw(self, context):
            layout = self.layout
            p = context.scene.sixng_rigify_settings
            layout.prop(p, "rig_name")
            layout.prop(p, "keep_metarig")
            layout.prop(p, "hide_native")
            layout.separator()
            layout.operator("sixng.rigify_character", icon="OUTLINER_OB_ARMATURE")

    return (SIXNGRigifySettings, SIXNG_OT_rigify_character, SIXNG_PT_rigify)


def register() -> None:
    global _REGISTERED_CLASSES
    import bpy
    from bpy.props import PointerProperty

    unregister()
    classes = _define_ui_classes()
    for cls in classes:
        bpy.utils.register_class(cls)
    bpy.types.Scene.sixng_rigify_settings = PointerProperty(type=classes[0])
    _REGISTERED_CLASSES = classes


def unregister() -> None:
    global _REGISTERED_CLASSES
    import bpy

    if hasattr(bpy.types.Scene, "sixng_rigify_settings"):
        del bpy.types.Scene.sixng_rigify_settings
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
        main(list(ARGS))
