"""Simplify a raw SixNG character armature and fold vertex weights inside Blender.

    blender --background --python scripts/blender_simplify_armature.py -- \\
        [model.glb] [--mode simple|helpers|both] [--duplicate] \\
        [--max-influences N] [--save out.blend] [--export-glb out.glb]

Matches SixNG Extractor's built-in `--rig simple` and `--rig helpers` passes
(`crates/sixng-core/src/outfit.rs::simplify_rig_with`) 1:1 without requiring
multiple exports from SixNG:

- `--mode simple` (default): keeps the ~68 core humanoid `SKEL_*` bones
  (excluding `SKEL_{L,R}_{Acromion,Scapula,Collarbone}` and secondary toes
  `SKEL_{L,R}_Toe{10,20}`, folding secondary toes into `SKEL_{L,R}_Toe0`),
  bakes any active `BM_*` / `GM_*` body-shape pose into rest-pose geometry
  while preserving all facial/jaw shape keys, folds collapsed bone weights onto
  their nearest kept ancestor (max 4 influences/vertex), and orthonormalizes
  the kept bone rest transforms.
- `--mode helpers`: keeps all `SKEL_*` and corrective/helper bones (`MH_*`,
  `RB_*`, `PH_*`, `FACIAL_*`, `FB_*`, etc.), collapsing only static `BM_*`
  (body-morph) and `GM_*` (garment-morph) shape layers (max 8 influences/vertex).
- `--mode both`: duplicates the raw native armature + meshes into two
  independent variants (`<Name>_Helpers` and `<Name>_Simple`) while keeping the
  original native armature untouched in the scene.

Options:
    <model.glb>           Optional path to a SixNG character GLB. If omitted
                          when run inside Blender, operates on the active or
                          selected SixNG armature already in the scene.
    --mode <mode>         Target rig mode: `simple` (default), `helpers`, or
                          `both` (creates both variants non-destructively).
    --duplicate           Keep the original native armature untouched and
                          simplify a deep copy (always implied by `--mode both`).
    --max-influences <N>  Override maximum bone weights per vertex (default: 4
                          for `simple`, 8 for `helpers`).
    --name <name>         Custom object name for the simplified armature (single
                          mode only).
    --save <path>         Save the resulting Blender scene as a `.blend` file.
    --export-glb <path>   Export simplified armature + meshes as `.glb` (for
                          `--mode both`, writes `<stem>_helpers.glb` and
                          `<stem>_simple.glb`).

Run from Blender's Scripting tab as well: either leave `ARGS` empty to simplify
the selected SixNG armature in-place, or set `ARGS` below (e.g.
`["--mode", "both"]`).
"""

from __future__ import annotations

import math
import os
import sys

# When run from Blender's Scripting tab: e.g. ["--mode", "both"] or ["character.glb", "--mode", "simple"]
ARGS: list[str] = []

# Exact parity with `crates/sixng-core/src/outfit.rs::is_simple_skel_bone`.
SIMPLE_EXCLUDED_SKEL: frozenset[str] = frozenset(
    {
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
    }
)

TOE_OVERRIDES: dict[str, str] = {
    "SKEL_L_Toe10": "SKEL_L_Toe0",
    "SKEL_L_Toe20": "SKEL_L_Toe0",
    "SKEL_R_Toe10": "SKEL_R_Toe0",
    "SKEL_R_Toe20": "SKEL_R_Toe0",
}

VALID_MODES: frozenset[str] = frozenset({"simple", "helpers", "both"})


def normalize_mode(raw: str) -> str:
    """Normalize CLI/UI mode aliases to `simple`, `helpers`, or `both`."""
    low = raw.strip().lower()
    if low in ("simple", "skel", "humanoid"):
        return "simple"
    if low in ("helpers", "baked-helpers", "baked_helpers", "simple-helpers", "simple_helpers"):
        return "helpers"
    if low in ("both", "all"):
        return "both"
    raise ValueError(f"unknown --mode {raw!r} (expected 'simple', 'helpers', or 'both')")


def parse_args(argv: list[str]) -> dict:
    """Parse CLI arguments after `--` (or ARGS in the Scripting tab)."""
    opts: dict = {
        "model": None,
        "mode": "simple",
        "duplicate": False,
        "max_influences": None,
        "name": None,
        "save": None,
        "export_glb": None,
    }
    it = iter(argv)
    for arg in it:
        if arg == "--mode":
            try:
                opts["mode"] = normalize_mode(next(it))
            except StopIteration:
                raise SystemExit("--mode requires 'simple', 'helpers', or 'both'")
            except ValueError as exc:
                raise SystemExit(str(exc))
        elif arg == "--duplicate":
            opts["duplicate"] = True
        elif arg == "--max-influences":
            try:
                val = int(next(it))
            except StopIteration:
                raise SystemExit("--max-influences requires a positive integer")
            except ValueError:
                raise SystemExit("--max-influences must be an integer")
            if val < 1:
                raise SystemExit("--max-influences must be >= 1")
            opts["max_influences"] = val
        elif arg == "--name":
            try:
                opts["name"] = next(it)
            except StopIteration:
                raise SystemExit("--name requires an armature name")
        elif arg == "--save":
            try:
                opts["save"] = next(it)
            except StopIteration:
                raise SystemExit("--save requires a file path")
        elif arg == "--export-glb":
            try:
                opts["export_glb"] = next(it)
            except StopIteration:
                raise SystemExit("--export-glb requires a file path")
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


def is_simple_skel_bone(name: str) -> bool:
    """True for core humanoid `SKEL_*` bones kept by SixNG's `--rig simple`."""
    return name.startswith("SKEL_") and name not in SIMPLE_EXCLUDED_SKEL


def is_baked_helper_bone(name: str) -> bool:
    """True for bones kept by SixNG's `--rig helpers` (all non-`BM_*`/`GM_*`)."""
    return not name.startswith("BM_") and not name.startswith("GM_")


def default_max_influences(mode: str) -> int:
    """Default per-vertex bone limit matching SixNG (`4` for simple, `8` for helpers)."""
    return 8 if mode == "helpers" else 4


def build_collapse_map(
    bone_parents: dict[str, str | None],
    mode: str,
) -> tuple[list[str], dict[str, str], dict[str, str | None]]:
    """Compute kept bones, old->kept mapping, and reparented kept hierarchy.

    Returns `(kept_order, old_to_kept, kept_parents)` matching
    `crates/sixng-core/src/outfit.rs::simplify_rig_with`.
    Raises `ValueError` if no core humanoid `SKEL_*` bones exist.
    """
    norm_mode = normalize_mode(mode)
    if norm_mode == "both":
        raise ValueError("build_collapse_map expects 'simple' or 'helpers', not 'both'")
    if not bone_parents or not any(is_simple_skel_bone(n) for n in bone_parents):
        raise ValueError("armature contains no core SKEL_* humanoid bones to simplify")

    keep_pred = is_simple_skel_bone if norm_mode == "simple" else is_baked_helper_bone
    kept_order = [n for n in bone_parents if keep_pred(n)]
    if not kept_order:
        raise ValueError(f"no bones matched keep rule for mode={norm_mode!r}")
    kept_set = set(kept_order)
    root_kept = "SKEL_ROOT" if "SKEL_ROOT" in kept_set else kept_order[0]
    max_steps = len(bone_parents) + 1

    old_to_kept: dict[str, str] = {}
    for name in bone_parents:
        if name in kept_set:
            old_to_kept[name] = name
            continue
        toe_target = TOE_OVERRIDES.get(name)
        if toe_target is not None and toe_target in kept_set:
            old_to_kept[name] = toe_target
            continue
        cur = bone_parents.get(name)
        steps = 0
        target = root_kept
        while cur is not None and steps < max_steps:
            if cur in kept_set:
                target = cur
                break
            cur = bone_parents.get(cur)
            steps += 1
        old_to_kept[name] = target

    kept_parents: dict[str, str | None] = {}
    for name in kept_order:
        cur = bone_parents.get(name)
        steps = 0
        parent_kept = None
        while cur is not None and steps < max_steps:
            if cur in kept_set:
                parent_kept = cur
                break
            cur = bone_parents.get(cur)
            steps += 1
        kept_parents[name] = parent_kept

    return kept_order, old_to_kept, kept_parents


def merge_vertex_weights(
    influences: list[tuple[str, float]],
    old_to_kept: dict[str, str],
    max_influences: int,
    fallback_bone: str | None = None,
) -> list[tuple[str, float]]:
    """Fold raw `(bone_name, weight)` influences onto kept bones and normalize.

    - Ignores zero/negative weights.
    - Maps each bone through `old_to_kept` and sums colliding targets.
    - Keeps the top `max_influences` sorted descending by weight (tie-broken by
      bone name for deterministic output) and normalizes to sum to `1.0`.
    """
    acc: dict[str, float] = {}
    for bone_name, weight in influences:
        if weight <= 0.0:
            continue
        target = old_to_kept.get(bone_name)
        if target is None:
            continue
        acc[target] = acc.get(target, 0.0) + float(weight)

    if not acc:
        if fallback_bone is not None:
            return [(fallback_bone, 1.0)]
        return []

    ordered = sorted(acc.items(), key=lambda kv: (-kv[1], kv[0]))
    if max_influences > 0:
        ordered = ordered[:max_influences]
    total = sum(w for _, w in ordered)
    if total <= 0.0:
        if fallback_bone is not None:
            return [(fallback_bone, 1.0)]
        return []
    inv = 1.0 / total
    return [(name, w * inv) for name, w in ordered]


def _dot3(a: tuple[float, float, float], b: tuple[float, float, float]) -> float:
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def _cross3(
    a: tuple[float, float, float],
    b: tuple[float, float, float],
) -> tuple[float, float, float]:
    return (
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    )


def _norm3(v: tuple[float, float, float]) -> tuple[float, float, float] | None:
    l2 = _dot3(v, v)
    if l2 <= 1e-12:
        return None
    inv = 1.0 / math.sqrt(l2)
    return (v[0] * inv, v[1] * inv, v[2] * inv)


def orthonormalize_columns(
    x_col: tuple[float, float, float],
    y_col: tuple[float, float, float],
) -> tuple[
    tuple[float, float, float],
    tuple[float, float, float],
    tuple[float, float, float],
]:
    """Gram-Schmidt orthonormal basis `(ex, ey, ez)` with unit scale and det=+1.

    Matches `crates/sixng-core/src/outfit.rs::orthonormalize_bind`.
    """
    ex = _norm3(x_col) or (1.0, 0.0, 0.0)
    d = _dot3(y_col, ex)
    y_orth = (y_col[0] - ex[0] * d, y_col[1] - ex[1] * d, y_col[2] - ex[2] * d)
    ey = _norm3(y_orth)
    if ey is None:
        alt = (1.0, 0.0, 0.0) if abs(ex[0]) < 0.9 else (0.0, 1.0, 0.0)
        da = _dot3(alt, ex)
        ey = _norm3((alt[0] - ex[0] * da, alt[1] - ex[1] * da, alt[2] - ex[2] * da)) or (0.0, 1.0, 0.0)
    ez = _norm3(_cross3(ex, ey)) or (0.0, 0.0, 1.0)
    return ex, ey, ez


def variant_export_path(base_path: str, mode: str) -> str:
    """Derive `<stem>_<mode><ext>` when exporting multiple variants (`--mode both`)."""
    root, ext = os.path.splitext(base_path)
    if not ext:
        ext = ".glb"
    return f"{root}_{mode}{ext}"


# ---------------------------------------------------------------------------
# Blender implementation (imported lazily so pure-Python tests run standalone)
# ---------------------------------------------------------------------------


def _orthonormalize_mat4(mat):
    from mathutils import Matrix

    x_col = (mat[0][0], mat[1][0], mat[2][0])
    y_col = (mat[0][1], mat[1][1], mat[2][1])
    ex, ey, ez = orthonormalize_columns(x_col, y_col)
    tx, ty, tz = mat[0][3], mat[1][3], mat[2][3]
    return Matrix(
        (
            (ex[0], ey[0], ez[0], tx),
            (ex[1], ey[1], ez[1], ty),
            (ex[2], ey[2], ez[2], tz),
            (0.0, 0.0, 0.0, 1.0),
        )
    )


def _matrix_is_identity(mat, eps: float = 1e-5) -> bool:
    for r in range(4):
        for c in range(4):
            target = 1.0 if r == c else 0.0
            if abs(mat[r][c] - target) > eps:
                return False
    return True


def _find_target_armature(explicit=None):
    import bpy

    if explicit is not None:
        return explicit

    active = bpy.context.active_object
    if active is not None:
        if active.type == "ARMATURE":
            return active
        if active.parent is not None and active.parent.type == "ARMATURE":
            return active.parent
        for mod in getattr(active, "modifiers", ()):
            if mod.type == "ARMATURE" and mod.object is not None:
                return mod.object

    for obj in bpy.context.selected_objects:
        if obj.type == "ARMATURE":
            return obj

    armatures = [obj for obj in bpy.context.scene.objects if obj.type == "ARMATURE"]
    for arm in armatures:
        if any(is_simple_skel_bone(b.name) for b in arm.data.bones):
            return arm
    if armatures:
        return armatures[0]
    raise RuntimeError("no armature found in the scene; pass a SixNG .glb or select an armature")


def _collect_bound_objects(arm) -> tuple[list, list]:
    """Return `(skinned_meshes, bone_children)` attached to `arm`."""
    import bpy

    skinned_meshes = []
    seen_ids: set[int] = set()
    bone_children = []

    for obj in bpy.context.scene.objects:
        if obj == arm:
            continue
        is_bound_mesh = False
        if obj.type == "MESH":
            for mod in obj.modifiers:
                if mod.type == "ARMATURE" and mod.object == arm:
                    is_bound_mesh = True
                    break
            if not is_bound_mesh and obj.parent == arm and obj.parent_type == "OBJECT" and len(obj.vertex_groups) > 0:
                is_bound_mesh = True
        if is_bound_mesh and obj.as_pointer() not in seen_ids:
            seen_ids.add(obj.as_pointer())
            skinned_meshes.append(obj)
        elif obj.parent == arm and obj.parent_type == "BONE" and obj.parent_bone:
            bone_children.append(obj)

    return skinned_meshes, bone_children


def _collect_hierarchy_objects(arm) -> list:
    """Return `arm` plus all bound meshes and descendant objects to duplicate together."""
    import bpy

    skinned_meshes, _bone_children = _collect_bound_objects(arm)
    collected = [arm]
    seen = {arm.as_pointer()}

    def _add(o):
        if o.as_pointer() not in seen:
            seen.add(o.as_pointer())
            collected.append(o)

    for m in skinned_meshes:
        _add(m)

    # Walk descendants of everything collected so nested attachments travel along.
    changed = True
    while changed:
        changed = False
        for obj in bpy.context.scene.objects:
            if obj.parent is not None and obj.parent.as_pointer() in seen and obj.as_pointer() not in seen:
                _add(obj)
                changed = True

    return collected


def _duplicate_character(arm, suffix: str, custom_name: str | None = None):
    """Deep-copy `arm` and all bound meshes/children into a new collection."""
    import bpy

    src_objs = _collect_hierarchy_objects(arm)
    base_name = custom_name or f"{arm.name}_{suffix}"

    coll = bpy.data.collections.new(base_name)
    bpy.context.scene.collection.children.link(coll)

    old_to_new: dict[int, object] = {}
    for obj in src_objs:
        dup = obj.copy()
        if obj.data is not None:
            dup.data = obj.data.copy()
        if obj == arm:
            dup.name = base_name
            if dup.data is not None:
                dup.data.name = base_name
        else:
            dup.name = f"{obj.name}_{suffix}"
        coll.objects.link(dup)
        old_to_new[obj.as_pointer()] = dup

    # Remap parent pointers and Armature modifiers to the duplicated hierarchy.
    for obj in src_objs:
        dup = old_to_new[obj.as_pointer()]
        if obj.parent is not None and obj.parent.as_pointer() in old_to_new:
            dup.parent = old_to_new[obj.parent.as_pointer()]
            dup.parent_type = obj.parent_type
            if obj.parent_type == "BONE":
                dup.parent_bone = obj.parent_bone
            dup.matrix_parent_inverse = obj.matrix_parent_inverse.copy()
        for mod in getattr(dup, "modifiers", ()):
            if mod.type == "ARMATURE" and mod.object is not None:
                mapped = old_to_new.get(mod.object.as_pointer())
                if mapped is not None:
                    mod.object = mapped
        # Update surface references on Curves hair objects if present.
        if dup.type == "CURVES" and getattr(dup.data, "surface", None) is not None:
            mapped = old_to_new.get(dup.data.surface.as_pointer())
            if mapped is not None:
                dup.data.surface = mapped

    bpy.context.view_layer.update()
    return old_to_new[arm.as_pointer()]


def _compute_skin_deltas(arm) -> tuple[dict[str, object], bool]:
    """Compute armature-space `S_i = P_i @ B_i^-1` for every bone in `arm`."""
    from mathutils import Matrix

    skin_mats: dict[str, object] = {}
    any_delta = False
    for bone in arm.data.bones:
        pb = arm.pose.bones.get(bone.name)
        b_mat = bone.matrix_local
        p_mat = pb.matrix if pb is not None else b_mat
        if pb is not None and abs(b_mat.determinant()) > 1e-12:
            s_mat = p_mat @ b_mat.inverted()
        else:
            s_mat = Matrix.Identity(4)
        if not _matrix_is_identity(s_mat):
            any_delta = True
        skin_mats[bone.name] = s_mat
    return skin_mats, any_delta


def _bake_mesh_geometry_and_fold_weights(
    mesh_obj,
    arm,
    skin_mats: dict[str, object],
    any_delta: bool,
    old_to_kept: dict[str, str],
    kept_set: set[str],
    root_kept: str,
    max_influences: int,
) -> tuple[int, int]:
    """Bake body-shape skin deltas (preserving shape keys) and fold weights.

    Returns `(vertices_processed, collapsed_groups_removed)`.
    """
    from mathutils import Matrix, Vector

    mesh = mesh_obj.data
    nverts = len(mesh.vertices)
    if nverts == 0:
        return 0, 0

    vg_names = [vg.name for vg in mesh_obj.vertex_groups]
    vg_is_arm_bone = [name in old_to_kept for name in vg_names]

    # Map mesh space <-> armature space for exact Armature-modifier LBS baking.
    arm_from_mesh = arm.matrix_world.inverted() @ mesh_obj.matrix_world
    mesh_from_arm = arm_from_mesh.inverted()

    # Pre-snapshot custom split normals before mutating vertex positions.
    has_custom_normals = bool(any_delta and getattr(mesh, "has_custom_normals", False))
    orig_corner_normals = None
    if has_custom_normals:
        corner_normals = getattr(mesh, "corner_normals", None)
        if corner_normals is not None and len(corner_normals) == len(mesh.loops):
            orig_corner_normals = [Vector(cn.vector) for cn in corner_normals]
        else:
            has_custom_normals = False

    # Pre-snapshot Basis coordinates if shape keys exist.
    shape_keys = mesh.shape_keys
    key_blocks = list(shape_keys.key_blocks) if shape_keys is not None and len(shape_keys.key_blocks) > 0 else []
    old_basis_cos = [Vector(kb_co.co) for kb_co in key_blocks[0].data] if key_blocks else None

    lin3_per_vert: list | None = [None] * nverts if (any_delta and (has_custom_normals or len(key_blocks) > 1)) else None
    new_positions: list | None = [None] * nverts if any_delta else None

    # Per-target-bone assignments: target_bone -> list of (vertex_index, weight)
    target_assignments: dict[str, list[tuple[int, float]]] = {}
    affected_verts: list[int] = []

    for v in mesh.vertices:
        vi = v.index
        bone_infs: list[tuple[str, float]] = []
        for g in v.groups:
            gi = g.group
            if gi < len(vg_is_arm_bone) and vg_is_arm_bone[gi] and g.weight > 0.0:
                bone_infs.append((vg_names[gi], float(g.weight)))

        if not bone_infs:
            if any_delta:
                base_co = old_basis_cos[vi] if old_basis_cos is not None else v.co
                new_positions[vi] = base_co.copy()
                if lin3_per_vert is not None:
                    lin3_per_vert[vi] = Matrix.Identity(3)
            continue

        affected_verts.append(vi)

        if any_delta:
            # Weighted linear-blend skinning matrix in armature space.
            m00 = m01 = m02 = m03 = 0.0
            m10 = m11 = m12 = m13 = 0.0
            m20 = m21 = m22 = m23 = 0.0
            m30 = m31 = m32 = m33 = 0.0
            w_sum = 0.0
            for bname, wf in bone_infs:
                sm = skin_mats.get(bname)
                if sm is None:
                    continue
                w_sum += wf
                m00 += sm[0][0] * wf
                m01 += sm[0][1] * wf
                m02 += sm[0][2] * wf
                m03 += sm[0][3] * wf
                m10 += sm[1][0] * wf
                m11 += sm[1][1] * wf
                m12 += sm[1][2] * wf
                m13 += sm[1][3] * wf
                m20 += sm[2][0] * wf
                m21 += sm[2][1] * wf
                m22 += sm[2][2] * wf
                m23 += sm[2][3] * wf
                m30 += sm[3][0] * wf
                m31 += sm[3][1] * wf
                m32 += sm[3][2] * wf
                m33 += sm[3][3] * wf
            if w_sum > 0.0:
                inv = 1.0 / w_sum
                lbs = Matrix(
                    (
                        (m00 * inv, m01 * inv, m02 * inv, m03 * inv),
                        (m10 * inv, m11 * inv, m12 * inv, m13 * inv),
                        (m20 * inv, m21 * inv, m22 * inv, m23 * inv),
                        (m30 * inv, m31 * inv, m32 * inv, m33 * inv),
                    )
                )
                mv = mesh_from_arm @ lbs @ arm_from_mesh
            else:
                mv = Matrix.Identity(4)

            base_co = old_basis_cos[vi] if old_basis_cos is not None else v.co
            new_positions[vi] = mv @ base_co
            if lin3_per_vert is not None:
                lin3_per_vert[vi] = mv.to_3x3()

        merged = merge_vertex_weights(bone_infs, old_to_kept, max_influences, fallback_bone=root_kept)
        for target_name, weight in merged:
            target_assignments.setdefault(target_name, []).append((vi, weight))

    # Write baked positions + shape key deltas + custom split normals.
    if any_delta and new_positions is not None:
        if key_blocks and old_basis_cos is not None:
            basis_data = key_blocks[0].data
            for vi in range(nverts):
                co = new_positions[vi]
                basis_data[vi].co = co
                mesh.vertices[vi].co = co
            for kb in key_blocks[1:]:
                kb_data = kb.data
                for vi in range(nverts):
                    delta = kb_data[vi].co - old_basis_cos[vi]
                    if delta.length_squared > 0.0:
                        kb_data[vi].co = new_positions[vi] + (lin3_per_vert[vi] @ delta)
                    else:
                        kb_data[vi].co = new_positions[vi]
        else:
            for vi in range(nverts):
                mesh.vertices[vi].co = new_positions[vi]

        if has_custom_normals and orig_corner_normals is not None and lin3_per_vert is not None:
            nmat_cache: list = [None] * nverts
            new_loop_normals = []
            for li, loop in enumerate(mesh.loops):
                vi = loop.vertex_index
                nmat = nmat_cache[vi]
                if nmat is None:
                    m3 = lin3_per_vert[vi]
                    nmat = m3.inverted().transposed() if abs(m3.determinant()) > 1e-10 else m3
                    nmat_cache[vi] = nmat
                nv = nmat @ orig_corner_normals[li]
                if nv.length_squared > 1e-12:
                    nv.normalize()
                    new_loop_normals.append(nv)
                else:
                    new_loop_normals.append(orig_corner_normals[li])
            mesh.normals_split_custom_set(new_loop_normals)

        mesh.update()

    # Remove all collapsed bone vertex groups and rebuild kept bone weights.
    removed_groups = 0
    for vg in list(mesh_obj.vertex_groups):
        if vg.name in old_to_kept and vg.name not in kept_set:
            mesh_obj.vertex_groups.remove(vg)
            removed_groups += 1

    # Clear existing bone weights on affected vertices in kept groups before writing merged totals.
    if affected_verts:
        for vg in mesh_obj.vertex_groups:
            if vg.name in kept_set:
                vg.remove(affected_verts)

    for target_name, vw_list in target_assignments.items():
        vg = mesh_obj.vertex_groups.get(target_name)
        if vg is None:
            vg = mesh_obj.vertex_groups.new(name=target_name)
        for vi, weight in vw_list:
            vg.add((vi,), weight, "REPLACE")

    return nverts, removed_groups


def _rebuild_armature_bones(
    arm,
    kept_order: list[str],
    kept_parents: dict[str, str | None],
    old_to_kept: dict[str, str],
    bone_children: list,
) -> tuple[int, int]:
    """Reparent and orthonormalize kept bones, remove collapsed bones, zero pose."""
    import bpy

    kept_set = set(kept_order)
    orig_count = len(arm.data.bones)

    # Snapshot posed armature-space transforms & bone lengths before Edit Mode.
    posed_mats: dict[str, object] = {}
    orig_lens: dict[str, float] = {}
    for name in kept_order:
        bone = arm.data.bones[name]
        pb = arm.pose.bones.get(name)
        posed_mats[name] = (pb.matrix if pb is not None else bone.matrix_local).copy()
        orig_lens[name] = max(float(bone.length), 1e-4)

    # Snapshot world transforms of any objects parented to collapsed bones.
    reparent_children = []
    for child in bone_children:
        old_bone = child.parent_bone
        if old_bone in old_to_kept and old_bone not in kept_set:
            reparent_children.append((child, child.matrix_world.copy(), old_to_kept[old_bone]))

    # Ensure Object Mode, select only `arm`, enter Edit Mode.
    if bpy.context.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    prev_hidden = arm.hide_viewport
    arm.hide_viewport = False
    bpy.ops.object.select_all(action="DESELECT")
    arm.select_set(True)
    bpy.context.view_layer.objects.active = arm

    bpy.ops.object.mode_set(mode="EDIT")
    eb = arm.data.edit_bones

    # Reparent kept bones before removing collapsed ancestors.
    for name in kept_order:
        b = eb.get(name)
        if b is None:
            continue
        p_name = kept_parents.get(name)
        b.use_connect = False
        b.parent = eb.get(p_name) if p_name is not None else None

    # Remove collapsed bones.
    for b in list(eb):
        if b.name not in kept_set:
            eb.remove(b)

    # Apply orthonormalized posed bind transforms to kept bones.
    for name in kept_order:
        b = eb.get(name)
        if b is None:
            continue
        ortho = _orthonormalize_mat4(posed_mats[name])
        b.head = (0.0, 0.0, 0.0)
        b.tail = (0.0, orig_lens[name], 0.0)
        b.matrix = ortho

    bpy.ops.object.mode_set(mode="OBJECT")

    # Zero all kept pose-bone transforms so the simplified rig has a clean rest pose.
    for pb in arm.pose.bones:
        pb.location = (0.0, 0.0, 0.0)
        pb.rotation_quaternion = (1.0, 0.0, 0.0, 0.0)
        pb.rotation_euler = (0.0, 0.0, 0.0)
        pb.rotation_axis_angle = (0.0, 0.0, 1.0, 0.0)
        pb.scale = (1.0, 1.0, 1.0)

    bpy.context.view_layer.update()

    # Reparent any bone-parented attachments (e.g. hair on BM_Head -> SKEL_Head) preserving world matrix.
    for child, world_mat, new_bone in reparent_children:
        child.parent = arm
        child.parent_type = "BONE"
        child.parent_bone = new_bone
        bpy.context.view_layer.update()
        child.matrix_world = world_mat

    arm.hide_viewport = prev_hidden
    bpy.context.view_layer.update()
    return orig_count, len(arm.data.bones)


def simplify_armature_in_place(
    arm,
    *,
    mode: str = "simple",
    max_influences: int | None = None,
) -> dict:
    """Simplify `arm` and all meshes bound to it in-place for `mode` (`simple` or `helpers`)."""
    import bpy

    norm_mode = normalize_mode(mode)
    if norm_mode == "both":
        raise ValueError("simplify_armature_in_place expects 'simple' or 'helpers'")
    limit = max_influences if max_influences is not None else default_max_influences(norm_mode)

    bpy.context.view_layer.update()
    bone_parents = {b.name: (b.parent.name if b.parent is not None else None) for b in arm.data.bones}
    kept_order, old_to_kept, kept_parents = build_collapse_map(bone_parents, norm_mode)
    kept_set = set(kept_order)
    root_kept = "SKEL_ROOT" if "SKEL_ROOT" in kept_set else kept_order[0]

    skin_mats, any_delta = _compute_skin_deltas(arm)
    skinned_meshes, bone_children = _collect_bound_objects(arm)

    total_verts = 0
    total_removed_vgs = 0
    for mesh_obj in skinned_meshes:
        nv, rg = _bake_mesh_geometry_and_fold_weights(
            mesh_obj,
            arm,
            skin_mats,
            any_delta,
            old_to_kept,
            kept_set,
            root_kept,
            limit,
        )
        total_verts += nv
        total_removed_vgs += rg

    orig_bones, kept_bones = _rebuild_armature_bones(
        arm,
        kept_order,
        kept_parents,
        old_to_kept,
        bone_children,
    )

    report = {
        "armature": arm.name,
        "mode": norm_mode,
        "original_bones": orig_bones,
        "kept_bones": kept_bones,
        "baked_pose_delta": any_delta,
        "meshes": len(skinned_meshes),
        "vertices": total_verts,
        "removed_vertex_groups": total_removed_vgs,
        "max_influences": limit,
    }
    print(
        f"simplify_armature [{norm_mode}]: '{arm.name}' {orig_bones} -> {kept_bones} bones, "
        f"{len(skinned_meshes)} meshes ({total_verts} verts, max_inf={limit}, baked_pose={any_delta})"
    )
    return report


def _export_armature_glb(arm, filepath: str, *, all_influences: bool = False) -> None:
    import bpy

    objs = _collect_hierarchy_objects(arm)
    if bpy.context.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    bpy.ops.object.select_all(action="DESELECT")
    for obj in objs:
        obj.hide_viewport = False
        obj.select_set(True)
    bpy.context.view_layer.objects.active = arm

    parent_dir = os.path.dirname(os.path.abspath(filepath))
    if parent_dir:
        os.makedirs(parent_dir, exist_ok=True)
    kwargs = {
        "filepath": filepath,
        "export_format": "GLB",
        "use_selection": True,
    }
    if all_influences:
        kwargs["export_all_influences"] = True
    try:
        bpy.ops.export_scene.gltf(**kwargs)
    except TypeError:
        kwargs.pop("export_all_influences", None)
        bpy.ops.export_scene.gltf(**kwargs)
    print(f"exported glb: {filepath}")


def simplify_armature(
    arm=None,
    *,
    mode: str = "simple",
    duplicate: bool = False,
    max_influences: int | None = None,
    name: str | None = None,
    export_glb: str | None = None,
) -> list[tuple[object, dict]]:
    """Run simplification for `simple`, `helpers`, or `both` on `arm` (or active scene armature)."""
    norm_mode = normalize_mode(mode)
    src_arm = _find_target_armature(arm)
    results: list[tuple[object, dict]] = []

    if norm_mode == "both":
        for sub_mode, suffix in (("helpers", "Helpers"), ("simple", "Simple")):
            dup_arm = _duplicate_character(src_arm, suffix)
            rep = simplify_armature_in_place(
                dup_arm,
                mode=sub_mode,
                max_influences=max_influences,
            )
            results.append((dup_arm, rep))
            if export_glb:
                _export_armature_glb(
                    dup_arm,
                    variant_export_path(export_glb, sub_mode),
                    all_influences=rep["max_influences"] > 4,
                )
    else:
        target_arm = src_arm
        if duplicate:
            suffix = "Helpers" if norm_mode == "helpers" else "Simple"
            target_arm = _duplicate_character(src_arm, suffix, custom_name=name)
        elif name:
            target_arm.name = name
        rep = simplify_armature_in_place(
            target_arm,
            mode=norm_mode,
            max_influences=max_influences,
        )
        results.append((target_arm, rep))
        if export_glb:
            _export_armature_glb(
                target_arm,
                export_glb,
                all_influences=rep["max_influences"] > 4,
            )

    return results


def main(argv: list[str]) -> None:
    import bpy

    opts = parse_args(argv)
    if opts["model"]:
        # Clear default startup cube/camera/light when importing from CLI.
        bpy.ops.wm.read_factory_settings(use_empty=True)
        bpy.ops.import_scene.gltf(filepath=opts["model"])

    simplify_armature(
        mode=opts["mode"],
        duplicate=opts["duplicate"],
        max_influences=opts["max_influences"],
        name=opts["name"],
        export_glb=opts["export_glb"],
    )

    if opts["save"]:
        save_dir = os.path.dirname(os.path.abspath(opts["save"]))
        if save_dir:
            os.makedirs(save_dir, exist_ok=True)
        bpy.ops.wm.save_as_mainfile(filepath=opts["save"])
        print(f"saved blend: {opts['save']}")


if __name__ == "__main__":
    raw_argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else ARGS
    main(raw_argv)
