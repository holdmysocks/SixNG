"""Make Blender hair curves of strand GLBs written by `sixng outfit --hair`
(or `sixng grooms --full`, one file per groom).

    blender --python scripts/blender_hair_curves.py -- <hair.glb> [<hair.glb> ...] [--model <model.glb>] [--save <file.blend>]

Each strand piece of the GLB becomes one hair curves object with these
attributes:

- `radius` (point): half the strand's width,
- `root_uv` (curve): the root UV the groom stores, a coordinate in one of
  the head mesh's UV sets (the GLB names it per piece: `head_uv_set`),
- `surface_uv_coordinate` (curve, with --model): the same root UV, with
  that UV set as the object's surface UV map, for Blender's hair tools
  (pieces whose set was not found, or where it overlaps itself under the
  roots, get the head's first UV map under each root instead),
- `clump` (curve, int): the strand's clump (1-based; 0 = not in a clump),
- `variant` (curve, int): the strand's colour variant (0-3),
- `colour` (point, when the GLB has COLOR_0): the strand's colour, linear
  RGB; such pieces get a hair material that uses it.

Guide strands (`<piece>_guides`) come in hidden, in a collection of their
own, for restyling. With --model the model GLB is imported first. Each hair
object is then parented to the armature bone the groom names, and to the
head mesh as its surface (so Blender's hair tools and the "Deform Curves on
Surface" node can use it). Run it from Blender's Scripting tab as well:
set ARGS below.
"""

import json
import struct
import sys

import bpy
from mathutils import Matrix, Quaternion, Vector
from mathutils.bvhtree import BVHTree
from mathutils.geometry import barycentric_transform, intersect_point_tri_2d

# when run from the Scripting tab: ["<hair.glb>", "--model", "<model.glb>"]
ARGS = []


def read_glb(path):
    with open(path, "rb") as f:
        data = f.read()
    if data[:4] != b"glTF":
        raise SystemExit(f"{path}: not a GLB")
    jlen = struct.unpack_from("<I", data, 12)[0]
    doc = json.loads(data[20:20 + jlen])
    bin_at = 20 + jlen
    blen = struct.unpack_from("<I", data, bin_at)[0]
    return doc, data[bin_at + 8:bin_at + 8 + blen]


def accessor(doc, buf, i):
    a = doc["accessors"][i]
    v = doc["bufferViews"][a["bufferView"]]
    width = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4}[a["type"]]
    fmt = {5126: "f", 5125: "I"}[a["componentType"]]
    off = v.get("byteOffset", 0) + a.get("byteOffset", 0)
    n = a["count"] * width
    return struct.unpack_from(f"<{n}{fmt}", buf, off), width


def add_attr(curves, name, kind, domain, values):
    at = curves.attributes.get(name) or curves.attributes.new(name, kind, domain)
    field = {"FLOAT": "value", "INT": "value", "FLOAT2": "vector", "FLOAT_COLOR": "color"}[kind]
    at.data.foreach_set(field, values)


def hair_material(coloured):
    """The strands' material: with `coloured`, a Principled Hair BSDF whose
    colour is the `colour` attribute (the export's COLOR_0) through a Gamma
    node; else a neutral brown."""
    name = "strand_hair_colour" if coloured else "strand_hair"
    m = bpy.data.materials.get(name)
    if m is None:
        m = bpy.data.materials.new(name)
        nt = m.node_tree
        nt.nodes.clear()
        out = nt.nodes.new("ShaderNodeOutputMaterial")
        bsdf = nt.nodes.new("ShaderNodeBsdfHairPrincipled")
        if coloured:
            bsdf.parametrization = "COLOR"
            at = nt.nodes.new("ShaderNodeAttribute")
            at.attribute_name = "colour"
            # the BSDF takes its colour as the hair's overall (multiple
            # scattering) colour, in which the game's strand colours come
            # out pale (a dark brown renders near white); squared they keep
            # their shade (set gamma 1 for the colours as they are)
            gamma = nt.nodes.new("ShaderNodeGamma")
            gamma.inputs["Gamma"].default_value = 2.0
            nt.links.new(at.outputs["Color"], gamma.inputs["Color"])
            nt.links.new(gamma.outputs[0], bsdf.inputs["Color"])
        else:
            bsdf.parametrization = "MELANIN"
            bsdf.inputs["Melanin Redness"].default_value = 0.3
        nt.links.new(bsdf.outputs[0], out.inputs[0])
    return m


# Change of basis from glTF Y-up (x, y, z) to Blender Z-up (x, -z, y)
_YUP_TO_ZUP = Matrix((
    (1.0, 0.0, 0.0, 0.0),
    (0.0, 0.0, -1.0, 0.0),
    (0.0, 1.0, 0.0, 0.0),
    (0.0, 0.0, 0.0, 1.0),
))
_ZUP_TO_YUP = _YUP_TO_ZUP.inverted()


def _node_local_matrix(node):
    if "matrix" in node and len(node["matrix"]) == 16:
        m = node["matrix"]
        # glTF stores column-major matrices; mathutils.Matrix takes rows
        return Matrix((
            (m[0], m[4], m[8], m[12]),
            (m[1], m[5], m[9], m[13]),
            (m[2], m[6], m[10], m[14]),
            (m[3], m[7], m[11], m[15]),
        ))
    t = node.get("translation", (0.0, 0.0, 0.0))
    r = node.get("rotation", (0.0, 0.0, 0.0, 1.0))  # glTF xyzw -> Blender wxyz
    s = node.get("scale", (1.0, 1.0, 1.0))
    return Matrix.LocRotScale(Vector(t), Quaternion((r[3], r[0], r[1], r[2])), Vector(s))


def _mesh_world_matrices(doc):
    """Per mesh index, its glTF node's world matrix converted to Blender Z-up."""
    nodes = doc.get("nodes", [])
    parents = {}
    for pi, node in enumerate(nodes):
        for ci in node.get("children", ()):
            parents[ci] = pi
    cache = {}

    def world_gltf(i):
        if i in cache:
            return cache[i]
        m = _node_local_matrix(nodes[i])
        if i in parents:
            m = world_gltf(parents[i]) @ m
        cache[i] = m
        return m

    out = {}
    for i, node in enumerate(nodes):
        if "mesh" in node and node["mesh"] not in out:
            out[node["mesh"]] = _YUP_TO_ZUP @ world_gltf(i) @ _ZUP_TO_YUP
    return out


def build(path):
    doc, buf = read_glb(path)
    node_mats = _mesh_world_matrices(doc)
    made = []
    for mi, mesh in enumerate(doc["meshes"]):
        ex = mesh.get("extras", {})
        k = ex.get("points_per_strand")
        prim = mesh["primitives"][0]
        attrs = prim["attributes"]
        if not k or "POSITION" not in attrs:
            continue
        pos, _ = accessor(doc, buf, attrs["POSITION"])
        n = len(pos) // 3 // k
        if n == 0:
            continue
        cv = bpy.data.hair_curves.new(mesh["name"])
        cv.add_curves([k] * n)
        # glTF Y-up to Blender Z-up: (x, y, z) -> (x, -z, y)
        flat = [0.0] * (n * k * 3)
        for i in range(n * k):
            x, y, z = pos[3 * i:3 * i + 3]
            flat[3 * i:3 * i + 3] = (x, -z, y)
        cv.attributes["position"].data.foreach_set("vector", flat)
        if "_WIDTH" in attrs:
            w, _ = accessor(doc, buf, attrs["_WIDTH"])
            add_attr(cv, "radius", "FLOAT", "POINT", [x * 0.5 for x in w])
        if "TEXCOORD_0" in attrs:
            uv, _ = accessor(doc, buf, attrs["TEXCOORD_0"])
            # one per strand (its root point); glTF V runs down, Blender's up
            root = []
            for s in range(n):
                u, v = uv[2 * s * k], uv[2 * s * k + 1]
                root += (u, 1.0 - v)
            add_attr(cv, "root_uv", "FLOAT2", "CURVE", root)
        for key, name in (("_CLUMP", "clump"), ("_VARIANT", "variant")):
            if key in attrs:
                vals, _ = accessor(doc, buf, attrs[key])
                add_attr(cv, name, "INT", "CURVE", [int(vals[s * k]) for s in range(n)])
        coloured = "COLOR_0" in attrs
        if coloured:
            # linear RGBA per point
            col, _ = accessor(doc, buf, attrs["COLOR_0"])
            add_attr(cv, "colour", "FLOAT_COLOR", "POINT", col)
        ob = bpy.data.objects.new(mesh["name"], cv)
        if mi in node_mats:
            ob.matrix_world = node_mats[mi]
        for key in ("slot", "placeholder", "groom", "grown", "share", "colour_set"):
            if key in ex:
                ob[key] = ex[key] if not isinstance(ex[key], (list, dict)) else json.dumps(ex[key])
        cv.materials.append(hair_material(coloured))
        made.append((ob, ex))
    return made


def head_mesh():
    best = None
    for ob in bpy.data.objects:
        if ob.type == "MESH" and ("_head_" in ob.name or ob.name.startswith("head_")) and "eyes" not in ob.name:
            if best is None or len(ob.data.vertices) > len(best.data.vertices):
                best = ob
    return best


def _evaluated_head(head):
    depsgraph = bpy.context.evaluated_depsgraph_get()
    ev = head.evaluated_get(depsgraph)
    me = ev.to_mesh()
    me.calc_loop_triangles()
    return ev, me, ev.matrix_world.copy()


def surface_uvs(ob, head):
    """The head mesh's UV under each strand root (nearest point on the evaluated head)."""
    ev, me, mw = _evaluated_head(head)
    try:
        tris = me.loop_triangles
        bvh = BVHTree.FromPolygons([mw @ v.co for v in me.vertices], [t.vertices[:] for t in tris])
        uvl = me.uv_layers[0].data
        cv = ob.data
        pos = cv.attributes["position"].data
        out = []
        for c in cv.curves:
            loc, _, idx, _ = bvh.find_nearest(ob.matrix_world @ pos[c.first_point_index].vector)
            if idx is None:
                out += (0.0, 0.0)
                continue
            t = tris[idx]
            vs = [mw @ me.vertices[v].co for v in t.vertices]
            us = [Vector((uvl[lp].uv.x, uvl[lp].uv.y, 0.0)) for lp in t.loops]
            uv = barycentric_transform(loc, *vs, *us)
            out += (uv.x, uv.y)
        return out
    finally:
        ev.to_mesh_clear()


def uv_misplacement(ob, head, layer, uv, samples=100):
    """Median distance (metres) from sample strand roots to the evaluated head
    point their UV names in `layer`; large where the UV set overlaps itself."""
    ev, me, mw = _evaluated_head(head)
    try:
        uvl = me.uv_layers[layer].data
        tris = []
        for t in me.loop_triangles:
            q = [uvl[lp].uv.copy() for lp in t.loops]
            tris.append((q, t.vertices, min(u.x for u in q), max(u.x for u in q), min(u.y for u in q), max(u.y for u in q)))
        cv = ob.data
        pos = cv.attributes["position"].data
        d = []
        for i in range(0, len(cv.curves), max(1, len(cv.curves) // samples)):
            u = Vector((uv[2 * i], uv[2 * i + 1]))
            root = ob.matrix_world @ pos[cv.curves[i].first_point_index].vector
            for q, vs, x0, x1, y0, y1 in tris:
                if x0 <= u.x <= x1 and y0 <= u.y <= y1 and intersect_point_tri_2d(u, q[0], q[1], q[2]):
                    at = barycentric_transform(u.to_3d(), *[w.to_3d() for w in q], *[mw @ me.vertices[v].co for v in vs])
                    d.append((at - root).length)
                    break
            else:
                d.append(float("inf"))
        d.sort()
        return d[len(d) // 2] if d else float("inf")
    finally:
        ev.to_mesh_clear()


def _pick_bone(ex, arm):
    """Choose the armature bone a hair piece rides on. Prefer `BM_Head` for head
    and facial hair so body-shape head scale/translation follows the head mesh;
    return `None` for multi-bone non-head grooms (e.g. full-body or leg hair)
    so a single limb bone's body-shape scale is not applied to the whole body."""
    bones = arm.data.bones
    named = [b for b in ex.get("bones", []) if b in bones]
    slot = (ex.get("slot") or "").lower()
    is_head_slot = slot in ("hair", "brows", "lashes", "beard")
    has_head_bone = any(b.lower().endswith("_head") for b in named)
    if (is_head_slot or has_head_bone) and "BM_Head" in bones:
        return "BM_Head"
    if is_head_slot or has_head_bone:
        return next((b for b in named if b.lower().endswith("_head")), "SKEL_Head" if "SKEL_Head" in bones else None)
    return named[0] if len(named) == 1 else None


def attach(made):
    arm = next((o for o in bpy.data.objects if o.type == "ARMATURE"), None)
    if arm is not None:
        for ob, ex in made:
            bone = _pick_bone(ex, arm)
            ob.parent = arm
            if bone:
                ob.parent_type = "BONE"
                ob.parent_bone = bone
                # Compute parent inverse from the bone's REST matrix (not its current
                # posed matrix) so Pose Mode transforms — including game preset
                # body-shape head scaling on BM_Head, --pose, and animation clips —
                # scale and translate the rest-space hair curves in lockstep with
                # the skinned head mesh.
                b = arm.data.bones[bone]
                rest_parent = b.matrix_local @ Matrix.Translation((0.0, b.length, 0.0))
                ob.matrix_parent_inverse = rest_parent.inverted()
                ob.matrix_basis = Matrix.Identity(4)
            else:
                ob.matrix_parent_inverse = Matrix.Identity(4)
                ob.matrix_basis = Matrix.Identity(4)
        bpy.context.view_layer.update()
    for ob, ex in made:
        head = bpy.data.objects.get(ex.get("head_mesh", "")) or head_mesh()
        if head is not None and head.data.uv_layers:
            ob.data.surface = head
            layers = head.data.uv_layers
            n = ex.get("head_uv_set")
            uv = None
            if n is not None and n < len(layers) and "root_uv" in ob.data.attributes:
                # the game's own root UVs, in the head UV set they belong to
                # (glTF TEXCOORD_n comes in as the n-th UV map), unless that
                # set overlaps itself where the strands grow (some lashes):
                # then a UV does not name one place on the head
                uv = [0.0] * (2 * len(ob.data.curves))
                ob.data.attributes["root_uv"].data.foreach_get("vector", uv)
                if uv_misplacement(ob, head, layers[n].name, uv) > 0.005:
                    print(f"{ob.name}: its UV set overlaps itself under the roots; using the first UV map")
                    uv = None
            if uv is not None:
                ob.data.surface_uv_map = layers[n].name
                add_attr(ob.data, "surface_uv_coordinate", "FLOAT2", "CURVE", uv)
            else:
                ob.data.surface_uv_map = layers[0].name
                add_attr(ob.data, "surface_uv_coordinate", "FLOAT2", "CURVE", surface_uvs(ob, head))


def main(argv):
    if not argv:
        raise SystemExit("usage: blender --python blender_hair_curves.py -- <hair.glb> [<hair.glb> ...] [--model <model.glb>] [--save <file.blend>]")
    model, save, hair = None, None, []
    it = iter(argv)
    for a in it:
        if a == "--model":
            model = next(it)
        elif a == "--save":
            save = next(it)
        else:
            hair.append(a)
    if model:
        bpy.ops.import_scene.gltf(filepath=model)
    made = [m for h in hair for m in build(h)]
    coll = bpy.data.collections.new("hair")
    guides = bpy.data.collections.new("hair guides")
    bpy.context.scene.collection.children.link(coll)
    bpy.context.scene.collection.children.link(guides)
    for ob, ex in made:
        (guides if ex.get("guides") else coll).objects.link(ob)
    attach(made)
    for ob, ex in made:
        ob.hide_render = ob.hide_viewport = bool(ex.get("guides"))
    strands = sum(len(ob.data.curves) for ob, ex in made if not ex.get("guides"))
    print(f"hair curves: {len(made)} objects, {strands} strands")
    if save:
        bpy.ops.wm.save_as_mainfile(filepath=save)


if __name__ == "__main__":
    main(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else ARGS)
