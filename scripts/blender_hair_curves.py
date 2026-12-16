"""Make Blender hair curves of strand GLBs written by `sixng outfit --hair`
(or `sixng grooms --full`, one file per groom).

    blender --python scripts/blender_hair_curves.py -- <hair.glb> [<hair.glb> ...] [--model <model.glb>] [--armature <name>] [--save <file.blend>] [--no-surface-deform] [--physics]

In Blender's Scripting tab (`ARGS = []`), click an already-imported character
armature or any of its meshes and press Run Script:
- **Case A:** Converts already-imported `.hair.glb` line-strip meshes in the
  scene directly into Blender Hair Curves and attaches them to the selected
  character.
- **Case B:** Re-binds existing Hair Curves objects to the selected character
  (e.g. after running `blender_simplify_armature.py`).
- **Case C:** Registers the `SixNG -> Hair Curves` 3D View sidebar panel and
  opens Blender's native file picker to import and attach a `.hair.glb` file.

Pass `--physics` (or enable **Enable Hair Physics (Cloth Guides)** in the
`SixNG -> Hair Curves` sidebar panel) to wire opt-in Cloth simulation on each
long hair piece's guide strands (`<piece>_sim_guides`), enable Collision on the
character's head/body meshes, and deform the dense Hair Curves from the
simulated guides via Geometry Nodes.

Each strand piece of the GLB becomes one hair curves object with these
attributes:

- `radius` (point): half the strand's width,
- `root_uv` (curve): the root UV the groom stores, a coordinate in one of
  the surface mesh's UV sets (the GLB names it per piece: `head_uv_set`),
- `surface_uv_coordinate` (curve, with --model): the same root UV, with
  that UV set as the object's surface UV map, for Blender's hair tools
  (pieces whose set was not found, or where it overlaps itself under the
  roots, get the surface's first UV map under each root instead),
- `clump` (curve, int): the strand's clump (1-based; 0 = not in a clump),
- `variant` (curve, int): the strand's colour variant (0-3),
- `colour` (point, when the GLB has COLOR_0): the strand's colour, linear
  RGB; such pieces get a hair material that uses it.

Guide strands (`<piece>_guides`) come in hidden, in a collection of their
own, for restyling. With --model the model GLB is imported first. Scalp hair
(`hair`) is parented to the head bone (`BM_Head` / `SKEL_Head`) with its
rest-pose inverse so body-shape scaling, poses, and animation clips move it in
lockstep with the head mesh. Facial hair (`brows`, `lashes`, `beard`), multi-bone
animal fur (`fur body`, `fur head`), and human body hair are bound to their
surface skin mesh via `rest_position` and Blender's "Deform Curves on Surface"
Geometry Nodes modifier so head shape keys (blinking, brow expressions, jaw
open) and bone posing deform them cleanly (pass `--no-surface-deform` to keep
static attachment). Run it from Blender's Scripting tab as well: set ARGS below.
"""

import json
import math
import struct
import sys

try:
    import bpy
    from mathutils import Matrix, Quaternion, Vector
    from mathutils.bvhtree import BVHTree
    from mathutils.geometry import barycentric_transform, intersect_point_tri_2d
    from mathutils.kdtree import KDTree
except ImportError:  # allow pure-Python unit tests outside Blender
    bpy = None
    Matrix = Quaternion = Vector = BVHTree = KDTree = None
    barycentric_transform = intersect_point_tri_2d = None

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
if Matrix is not None:
    _YUP_TO_ZUP = Matrix((
        (1.0, 0.0, 0.0, 0.0),
        (0.0, 0.0, -1.0, 0.0),
        (0.0, 1.0, 0.0, 0.0),
        (0.0, 0.0, 0.0, 1.0),
    ))
    _ZUP_TO_YUP = _YUP_TO_ZUP.inverted()
else:
    _YUP_TO_ZUP = _ZUP_TO_YUP = None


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
        for key in ("slot", "placeholder", "groom", "grown", "guides", "share", "colour_set", "garment_fur", "surface_mesh", "bones", "head_uv_set"):
            if key in ex:
                ob[key] = ex[key] if not isinstance(ex[key], (list, dict)) else json.dumps(ex[key])
        cv.materials.append(hair_material(coloured))
        made.append((ob, ex))
    return made


def _to_plain_prop(val):
    if hasattr(val, "to_dict"):
        return {k: _to_plain_prop(v) for k, v in val.to_dict().items()}
    if hasattr(val, "to_list"):
        return [_to_plain_prop(v) for v in val.to_list()]
    if isinstance(val, (list, tuple)):
        return [_to_plain_prop(v) for v in val]
    if isinstance(val, dict):
        return {k: _to_plain_prop(v) for k, v in val.items()}
    return val


def extract_extras_from_custom_props(props):
    """Normalize Blender custom properties into the `ex` metadata dict used by `attach()`."""
    ex = {}
    for key in (
        "slot",
        "placeholder",
        "groom",
        "grown",
        "guides",
        "share",
        "colour_set",
        "garment_fur",
        "surface_mesh",
        "bones",
        "head_uv_set",
        "points_per_strand",
        "strands",
    ):
        if key not in props:
            continue
        val = _to_plain_prop(props[key])
        if key == "bones" and isinstance(val, str):
            try:
                parsed = json.loads(val)
                if isinstance(parsed, list):
                    val = parsed
            except Exception:
                val = [val] if val else []
        elif key in ("garment_fur", "guides", "grown"):
            val = bool(val)
        elif key in ("points_per_strand", "strands", "head_uv_set") and isinstance(val, (int, float)):
            val = int(val)
        ex[key] = val
    return ex


def is_imported_hair_mesh_extras(props):
    """True when a Blender `MESH` object's custom properties identify an imported `.hair.glb` line-strip mesh."""
    if not props:
        return False
    k = props.get("points_per_strand")
    if not isinstance(k, (int, float)) or int(k) < 2:
        return False
    return any(key in props for key in ("slot", "groom", "strands", "guides", "placeholder"))


def select_in_scene_hair_mode(imported_hair_meshes, existing_hair_curves, interactive):
    """Choose zero-arg Scripting-tab action: `convert_meshes`, `rebind_curves`, `pick_file`, or `usage`."""
    if imported_hair_meshes:
        return "convert_meshes"
    if existing_hair_curves:
        return "rebind_curves"
    if interactive:
        return "pick_file"
    return "usage"


def parse_args(argv):
    """Parse CLI arguments after `--` (or `ARGS` in Blender's Scripting tab)."""
    opts = {
        "model": None,
        "save": None,
        "armature": None,
        "surface_deform": True,
        "physics": False,
        "hair": [],
    }
    it = iter(argv)
    for a in it:
        if a == "--model":
            try:
                opts["model"] = next(it)
            except StopIteration:
                raise SystemExit("--model requires a path")
        elif a == "--save":
            try:
                opts["save"] = next(it)
            except StopIteration:
                raise SystemExit("--save requires a path")
        elif a == "--armature":
            try:
                opts["armature"] = next(it)
            except StopIteration:
                raise SystemExit("--armature requires an object name")
        elif a == "--no-surface-deform":
            opts["surface_deform"] = False
        elif a == "--physics":
            opts["physics"] = True
        elif a in ("-h", "--help"):
            print(__doc__)
            raise SystemExit(0)
        elif a.startswith("-"):
            raise SystemExit(f"unknown option: {a}")
        else:
            opts["hair"].append(a)
    return opts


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


def resolve_target_armature(explicit_name=None):
    """Resolve the target character armature from explicit name, active/selected armature or child mesh, or scene."""
    if explicit_name:
        ob = bpy.data.objects.get(explicit_name)
        if ob is not None:
            arm = _armature_of_object(ob)
            if arm is not None:
                return arm
    active = getattr(bpy.context, "active_object", None)
    arm = _armature_of_object(active)
    if arm is not None:
        return arm
    for obj in getattr(bpy.context, "selected_objects", ()):
        arm = _armature_of_object(obj)
        if arm is not None:
            return arm
    arms = [o for o in bpy.data.objects if o.type == "ARMATURE"]
    for a in arms:
        if any(b.name.startswith("SKEL_") for b in a.data.bones):
            return a
    return arms[0] if arms else None


def convert_imported_hair_mesh(mesh_ob):
    """Convert an already-imported `.hair.glb` line-strip `MESH` object into a Blender `CURVES` object."""
    me = mesh_ob.data
    raw_props = {}
    for k in me.keys():
        if not k.startswith("_"):
            raw_props[k] = me[k]
    for k in mesh_ob.keys():
        if not k.startswith("_"):
            raw_props[k] = mesh_ob[k]
    ex = extract_extras_from_custom_props(raw_props)
    k = int(ex.get("points_per_strand") or 0)
    n_verts = len(me.vertices)
    if k < 2 or n_verts < k or n_verts % k != 0:
        return None
    n = n_verts // k
    base_name = mesh_ob.name
    mesh_ob.name = f"__sixng_tmp_hair_{base_name}"

    cv = bpy.data.hair_curves.new(base_name)
    cv.add_curves([k] * n)
    flat = [0.0] * (n_verts * 3)
    me.vertices.foreach_get("co", flat)
    cv.attributes["position"].data.foreach_set("vector", flat)

    if "_WIDTH" in me.attributes and len(me.attributes["_WIDTH"].data) == n_verts:
        widths = [0.0] * n_verts
        me.attributes["_WIDTH"].data.foreach_get("value", widths)
        add_attr(cv, "radius", "FLOAT", "POINT", [w * 0.5 for w in widths])

    for src_attr, dst_attr in (("_CLUMP", "clump"), ("_VARIANT", "variant")):
        if src_attr in me.attributes and len(me.attributes[src_attr].data) == n_verts:
            vals = [0.0] * n_verts
            me.attributes[src_attr].data.foreach_get("value", vals)
            add_attr(cv, dst_attr, "INT", "CURVE", [int(round(vals[s * k])) for s in range(n)])

    col_attr = me.attributes.get("Color") or me.attributes.get("COLOR_0")
    coloured = col_attr is not None and len(col_attr.data) == n_verts
    if coloured:
        col = [0.0] * (n_verts * 4)
        col_attr.data.foreach_get("color", col)
        add_attr(cv, "colour", "FLOAT_COLOR", "POINT", col)

    ob = bpy.data.objects.new(base_name, cv)
    ob.matrix_world = mesh_ob.matrix_world.copy()
    for key in ("slot", "placeholder", "groom", "grown", "guides", "share", "colour_set", "garment_fur", "surface_mesh", "bones", "head_uv_set"):
        if key in ex:
            ob[key] = ex[key] if not isinstance(ex[key], (list, dict)) else json.dumps(ex[key])
    cv.materials.append(hair_material(coloured))

    # Remove the converted raw line-strip mesh so it does not double-render.
    old_mesh = mesh_ob.data
    bpy.data.objects.remove(mesh_ob, do_unlink=True)
    if old_mesh.users == 0:
        bpy.data.meshes.remove(old_mesh)
    return ob, ex


def _find_imported_hair_meshes():
    selected = [
        o for o in getattr(bpy.context, "selected_objects", ())
        if o.type == "MESH" and (is_imported_hair_mesh_extras(o) or is_imported_hair_mesh_extras(o.data))
    ]
    if selected:
        return selected
    return [
        o for o in bpy.data.objects
        if o.type == "MESH" and (is_imported_hair_mesh_extras(o) or is_imported_hair_mesh_extras(o.data))
    ]


def _find_scene_hair_curves(arm=None):
    selected = [o for o in getattr(bpy.context, "selected_objects", ()) if o.type == "CURVES"]
    if selected:
        return selected
    curves = [o for o in bpy.data.objects if o.type == "CURVES"]
    if arm is not None and len(curves) > 0:
        arm_meshes = {
            o for o in bpy.data.objects
            if o.type == "MESH" and (o.parent == arm or any(m.type == "ARMATURE" and m.object == arm for m in o.modifiers))
        }
        scoped = [o for o in curves if o.parent == arm or o.parent in arm_meshes]
        if scoped:
            return scoped
    return curves


def _ensure_hair_collections():
    coll = bpy.data.collections.get("hair") or bpy.data.collections.new("hair")
    guides = bpy.data.collections.get("hair guides") or bpy.data.collections.new("hair guides")
    if coll.name not in bpy.context.scene.collection.children:
        bpy.context.scene.collection.children.link(coll)
    if guides.name not in bpy.context.scene.collection.children:
        bpy.context.scene.collection.children.link(guides)
    return coll, guides


def _ensure_sim_collection():
    sim = bpy.data.collections.get("hair sim") or bpy.data.collections.new("hair sim")
    if sim.name not in bpy.context.scene.collection.children:
        bpy.context.scene.collection.children.link(sim)
    return sim


def compute_pin_weights(k):
    """Per-CV Cloth `Pin` vertex-group weights for a guide strand with `k` points:
    `1.0` at the scalp root (CV 0), fading smoothly over the first 1-2 segments
    so roots stay locked without hard kinks, and `0.0` along the free tail."""
    k = max(0, int(k))
    if k == 0:
        return []
    out = [0.0] * k
    out[0] = 1.0
    if k >= 6:
        out[1] = 0.75
    elif k >= 2:
        out[1] = 0.5
    if k >= 8:
        out[2] = 0.25
    return out


def is_physics_eligible_piece(ex, k_dense, has_guides):
    """True when a dense hair piece should receive Cloth Guide physics:
    must not be a guide itself, must have a paired `_guides` curves object,
    must have at least 4 CVs per strand (skipping short 2-3 CV fuzz), and
    must not be facial hair (`brows`, `lashes`, `beard`)."""
    if not has_guides or ex.get("guides") or int(k_dense) < 4:
        return False
    slot = (ex.get("slot") or "").lower()
    if slot in _FACIAL_HAIR_SLOTS:
        return False
    return True


def pair_dense_with_guides(items):
    """Pair dense hair pieces with their guide curves objects.
    `items` is an iterable of `(name, ex)` pairs. Returns `{dense_name: guide_name}`
    matching `<name>_guides` first, then `(slot, groom)` fallback."""
    guide_names = set()
    guides_by_key = {}
    dense = []
    for name, ex in items:
        if ex.get("guides") or name.endswith("_guides"):
            guide_names.add(name)
            key = ((ex.get("slot") or "").lower(), str(ex.get("groom") or ""))
            if key[1] and key not in guides_by_key:
                guides_by_key[key] = name
        else:
            dense.append((name, ex))
    pairs = {}
    for name, ex in dense:
        exact = f"{name}_guides"
        if exact in guide_names:
            pairs[name] = exact
            continue
        key = ((ex.get("slot") or "").lower(), str(ex.get("groom") or ""))
        if key[1] and key in guides_by_key:
            pairs[name] = guides_by_key[key]
    return pairs


def build_sim_guide_ribbon_geometry(guide_strands, width=0.002):
    """Build thin quad-ribbon geometry `(verts, faces)` from guide strands so
    Blender's Cloth collision BVH has real faces (edge-only polylines fall
    straight through Collision meshes).

    Each CV `j` of guide `g` becomes an interleaved vertex pair:
    - `2 * (g * k + j)`: original guide spine point `p_j`
    - `2 * (g * k + j) + 1`: transverse extruded twin `p_j + side` (`width` m)
    and each segment `(j, j + 1)` becomes one quad face."""
    verts = []
    faces = []
    w = max(1e-4, float(width))
    for strand in guide_strands:
        k = len(strand)
        if k < 2:
            continue
        p0 = strand[0]
        p1 = strand[-1]
        dx, dy, dz = p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]
        dlen = math.sqrt(dx * dx + dy * dy + dz * dz)
        if dlen < 1e-6:
            # Fallback to first non-zero segment
            for j in range(1, k):
                dx = strand[j][0] - p0[0]
                dy = strand[j][1] - p0[1]
                dz = strand[j][2] - p0[2]
                dlen = math.sqrt(dx * dx + dy * dy + dz * dz)
                if dlen >= 1e-6:
                    break
        if dlen >= 1e-6:
            tx, ty, tz = dx / dlen, dy / dlen, dz / dlen
            # Cross tangent with reference axis (Z-up unless nearly vertical)
            if abs(tz) < 0.9:
                sx, sy, sz = ty, -tx, 0.0
            else:
                sx, sy, sz = 0.0, tz, -ty
            slen = math.sqrt(sx * sx + sy * sy + sz * sz)
            if slen >= 1e-6:
                sx, sy, sz = (sx / slen) * w, (sy / slen) * w, (sz / slen) * w
            else:
                sx, sy, sz = w, 0.0, 0.0
        else:
            sx, sy, sz = w, 0.0, 0.0

        base = len(verts)
        for px, py, pz in strand:
            verts.append((px, py, pz))
            verts.append((px + sx, py + sy, pz + sz))
        for j in range(k - 1):
            a0 = base + 2 * j
            b0 = a0 + 1
            a1 = a0 + 2
            b1 = a0 + 3
            faces.append((a0, b0, b1, a1))
    return verts, faces


def compute_guide_bindings(dense_roots, dense_clumps, guide_roots, k_dense, k_guide, vert_stride=1):
    """Precompute per-point guide vertex indices (`g0, g1, g2`) and per-curve
    blend weights `(w0, w1, w2)` mapping dense strands onto a guide mesh whose
    primary spine CVs sit at `(guide_idx * k_guide + cv_idx) * vert_stride`
    (`vert_stride = 2` for quad-ribbon sim guides).

    - Single-guide clump pieces (e.g. dreadlocks where `clump` in `1..=G` maps
      directly to guide `clump - 1` within 6 cm of the strand root) lock every
      strand in the clump to its single guide `(g, g, g)` with weight `(1, 0, 0)`
      so locks swing cohesively without splitting.
    - All other hair uses smooth top-3 nearest-guide inverse-distance-squared
      weights normalized to sum to `1.0`."""
    n_dense = len(dense_roots)
    n_guide = len(guide_roots)
    if n_dense == 0 or n_guide == 0 or k_dense < 1 or k_guide < 1:
        return [], [], [], []

    # Check whether `dense_clumps` is a direct 1-based guide index (mode-16 locks).
    use_clump_lock = False
    if dense_clumps and len(dense_clumps) == n_dense:
        valid_dists = []
        nonzero = 0
        all_in_range = True
        for i in range(n_dense):
            c = int(dense_clumps[i])
            if c <= 0:
                continue
            if c > n_guide:
                all_in_range = False
                break
            nonzero += 1
            rx, ry, rz = dense_roots[i]
            gx, gy, gz = guide_roots[c - 1]
            d = math.sqrt((rx - gx) ** 2 + (ry - gy) ** 2 + (rz - gz) ** 2)
            valid_dists.append(d)
        if all_in_range and nonzero * 2 >= n_dense and valid_dists:
            valid_dists.sort()
            if valid_dists[len(valid_dists) // 2] < 0.06:
                use_clump_lock = True

    kd = None
    if not use_clump_lock and KDTree is not None and n_guide > 3:
        kd = KDTree(n_guide)
        for gi, gr in enumerate(guide_roots):
            kd.insert(gr, gi)
        kd.balance()

    cv_map = [
        int(round(j * (k_guide - 1) / max(1, k_dense - 1))) if k_dense > 1 else 0
        for j in range(k_dense)
    ]

    g0_verts = [0] * (n_dense * k_dense)
    g1_verts = [0] * (n_dense * k_dense)
    g2_verts = [0] * (n_dense * k_dense)
    weights = [0.0] * (n_dense * 3)
    k_pick = min(3, n_guide)

    for s in range(n_dense):
        c = int(dense_clumps[s]) if (use_clump_lock and dense_clumps) else 0
        if use_clump_lock and 1 <= c <= n_guide:
            gi0 = gi1 = gi2 = c - 1
            w0, w1, w2 = 1.0, 0.0, 0.0
        else:
            r = dense_roots[s]
            if kd is not None:
                found = kd.find_n(r, k_pick)
                picks = [(idx, dist) for _, idx, dist in found]
            else:
                rx, ry, rz = r
                dists = [
                    (math.sqrt((rx - gx) ** 2 + (ry - gy) ** 2 + (rz - gz) ** 2), gi)
                    for gi, (gx, gy, gz) in enumerate(guide_roots)
                ]
                dists.sort()
                picks = [(gi, d) for d, gi in dists[:k_pick]]
            raw = [1.0 / (d * d + 1e-6) for _, d in picks]
            tot = sum(raw)
            norm = [v / tot for v in raw]
            while len(picks) < 3:
                picks.append((picks[-1][0], 0.0))
                norm.append(0.0)
            gi0, gi1, gi2 = picks[0][0], picks[1][0], picks[2][0]
            w0, w1, w2 = norm[0], norm[1], norm[2]

        weights[3 * s] = w0
        weights[3 * s + 1] = w1
        weights[3 * s + 2] = w2
        stride = max(1, int(vert_stride))
        b0, b1, b2 = gi0 * k_guide * stride, gi1 * k_guide * stride, gi2 * k_guide * stride
        base = s * k_dense
        for j, jg in enumerate(cv_map):
            off = jg * stride
            g0_verts[base + j] = b0 + off
            g1_verts[base + j] = b1 + off
            g2_verts[base + j] = b2 + off

    return g0_verts, g1_verts, g2_verts, weights


_NON_SKIN_TOKENS = (
    "eyes", "_eye_", "eye_0", "eyecap", "teeth", "tongue",
    "feather", "_fur_", "icosphere", "hair", "brows", "lashes", "beard",
)
_RIGID_HEAD_SLOTS = ("hair",)
_FACIAL_HAIR_SLOTS = ("brows", "lashes", "beard")
_HEAD_SLOTS = _RIGID_HEAD_SLOTS + _FACIAL_HAIR_SLOTS
_BODY_HAIR_TOKENS = ("body hair", "bodyhair", "leghair", "armhair", "chesthair", "genitalhair")
_BODY_BONE_PREFIXES = (
    "skel_spine", "skel_pelvis", "skel_l_thigh", "skel_r_thigh",
    "skel_l_calf", "skel_r_calf", "skel_l_upperarm", "skel_r_upperarm",
    "skel_l_forearm", "skel_r_forearm", "skel_l_clavicle", "skel_r_clavicle",
    "skel_tail", "facial_c_snout", "mh_l_bum", "mh_r_butt",
)


def is_skin_mesh_name(name):
    """True when a Blender mesh object name looks like a body/head skin surface
    rather than eyes, teeth, tongue, feather cards, fur placeholders, or probes."""
    low = (name or "").lower()
    if low in ("icosphere", "sphere", "cube", "plane"):
        return False
    return not any(tok in low for tok in _NON_SKIN_TOKENS)


def is_garment_fur_piece(ex):
    """True when a strand piece is clothing-with-fur (novelty animal costumes,
    tails, gloves, masks, fur-trimmed garments) that should bind to its
    underlying clothing mesh via `Deform Curves on Surface`."""
    if ex.get("garment_fur"):
        return True
    slot = (ex.get("slot") or "").lower()
    if not slot or slot in _HEAD_SLOTS or slot.startswith("fur") or any(tok in slot for tok in _BODY_HAIR_TOKENS):
        return False
    return bool(ex.get("surface_mesh") or ex.get("placeholder"))


def matches_surface_placeholder(mesh_name, placeholder):
    """True when a Blender mesh object name belongs to `placeholder`
    (matching `<placeholder>`, `<placeholder>/geom00_0`, `<placeholder>.001`,
    or `<placeholder_stem>` without `_full`)."""
    if not mesh_name or not placeholder:
        return False
    m_lo = mesh_name.lower()
    p_lo = placeholder.lower()
    if m_lo == p_lo or m_lo.startswith(p_lo + "/") or m_lo.startswith(p_lo + "."):
        return True
    m_base = m_lo.split("/", 1)[0].split(".", 1)[0]
    p_stem = p_lo[:-5] if p_lo.endswith("_full") else p_lo
    m_stem = m_base[:-5] if m_base.endswith("_full") else m_base
    return m_stem == p_stem


def packed_tri_uvs(tri_index, grid_n, margin=0.05):
    """Return 3 non-overlapping `(u, v)` corners for `tri_index` packed into
    a `grid_n x grid_n` atlas (2 right triangles per cell, inset by `margin`
    so neighbouring triangles never touch in Blender's `Deform Curves on Surface`)."""
    cell = tri_index // 2
    upper = tri_index & 1
    gx = cell % grid_n
    gy = cell // grid_n
    inv = 1.0 / max(1, grid_n)
    m = margin
    if upper == 0:
        a = ((gx + m) * inv, (gy + m) * inv)
        b = ((gx + 1.0 - 2.0 * m) * inv, (gy + m) * inv)
        c = ((gx + m) * inv, (gy + 1.0 - 2.0 * m) * inv)
    else:
        a = ((gx + 1.0 - m) * inv, (gy + 1.0 - m) * inv)
        b = ((gx + 2.0 * m) * inv, (gy + 1.0 - m) * inv)
        c = ((gx + 1.0 - m) * inv, (gy + 2.0 * m) * inv)
    return (a, b, c)


def is_surface_deform_piece(ex, named_bones, arm_bones):
    """True when a hair/fur piece should deform via Blender's `Deform Curves on
    Surface` modifier on its skin or clothing mesh rather than riding on a single
    rigid bone: facial hair (`brows`, `lashes`, `beard`), clothing-with-fur,
    multi-bone animal fur, and human body/limb hair."""
    if is_garment_fur_piece(ex):
        return True
    slot = (ex.get("slot") or "").lower()
    if slot in _FACIAL_HAIR_SLOTS:
        return True
    if slot in _RIGID_HEAD_SLOTS:
        return False
    if slot.startswith("fur"):
        return len(named_bones) > 1 or bool(arm_bones)
    if any(tok in slot for tok in _BODY_HAIR_TOKENS):
        return True
    if len(named_bones) <= 1:
        return False
    # Standalone groom export (`sixng grooms --full`, no slot): detect multi-bone
    # animal fur or body hair when the armature has no human `BM_Head` or the
    # groom spans spine/limb/tail/snout bones.
    has_bm_head = "BM_Head" in arm_bones
    if not has_bm_head:
        return True
    return any(b.lower().startswith(_BODY_BONE_PREFIXES) for b in named_bones)


def pick_bone_name(ex, arm_bones):
    """Choose the armature bone a rigid hair piece rides on. Prefer `BM_Head`
    for head and facial hair so body-shape head scale/translation follows the
    head mesh; return `None` for multi-bone non-head grooms."""
    named = [b for b in ex.get("bones", []) if b in arm_bones]
    slot = (ex.get("slot") or "").lower()
    is_head_slot = slot in _HEAD_SLOTS
    has_head_bone = any(b.lower().endswith("_head") for b in named)
    if is_surface_deform_piece(ex, named, arm_bones):
        return None
    if (is_head_slot or has_head_bone) and "BM_Head" in arm_bones:
        return "BM_Head"
    if is_head_slot or has_head_bone:
        return next((b for b in named if b.lower().endswith("_head")), "SKEL_Head" if "SKEL_Head" in arm_bones else None)
    return named[0] if len(named) == 1 else None


def head_mesh(arm=None):
    best = None
    candidates = _skin_mesh_candidates(arm) if arm is not None else list(bpy.data.objects)
    for ob in candidates:
        low = ob.name.lower()
        if ob.type == "MESH" and ("_head_" in low or low.startswith("head_")) and is_skin_mesh_name(ob.name):
            if best is None or len(ob.data.vertices) > len(best.data.vertices):
                best = ob
    return best


def _skin_mesh_candidates(arm):
    """Candidate skin meshes with UV layers (preferring meshes rigged to `arm`)."""
    all_skin = [
        o for o in bpy.data.objects
        if o.type == "MESH" and o.data.uv_layers and len(o.data.vertices) >= 32 and is_skin_mesh_name(o.name)
    ]
    if arm is not None:
        rigged = [o for o in all_skin if o.parent == arm or any(m.type == "ARMATURE" and m.object == arm for m in o.modifiers)]
        if rigged:
            return rigged
    return all_skin


def _rest_mesh_bvh(mesh_ob):
    me = mesh_ob.data
    me.calc_loop_triangles()
    return BVHTree.FromPolygons([v.co.copy() for v in me.vertices], [t.vertices[:] for t in me.loop_triangles])


def _pick_surface_mesh(ob, ex, skin_bvhs):
    """Choose the skin or clothing mesh a hair or fur piece grows on. Clothing
    fur matches its `surface_mesh` / `placeholder` clothing mesh first; head
    pieces use `head_mesh`; animal body fur, birds without a separate head mesh,
    and human body hair pick the nearest skin mesh by sampled rest-pose root
    distance."""
    slot = (ex.get("slot") or "").lower()
    named = ex.get("head_mesh", "")
    if named:
        cand = bpy.data.objects.get(named)
        if cand is not None and cand.type == "MESH" and cand.data.uv_layers and is_skin_mesh_name(cand.name):
            return cand
    surf_target = ex.get("surface_mesh") or (ex.get("placeholder") if is_garment_fur_piece(ex) else "")
    if surf_target:
        matched = [
            o for o in bpy.data.objects
            if o.type == "MESH" and len(o.data.vertices) >= 3 and matches_surface_placeholder(o.name, surf_target)
        ]
        if len(matched) == 1:
            return matched[0]
        if len(matched) > 1:
            bvh_map = {o: b for o, b in skin_bvhs}
            sub_bvhs = [(o, bvh_map.get(o) or _rest_mesh_bvh(o)) for o in matched]
            cv = ob.data
            pos = cv.attributes["position"].data
            nc = len(cv.curves)
            if nc == 0:
                return sub_bvhs[0][0]
            step = max(1, nc // 32)
            roots = [pos[cv.curves[i].first_point_index].vector.copy() for i in range(0, nc, step)]
            best_ob, best_med = sub_bvhs[0][0], float("inf")
            for cand, bvh in sub_bvhs:
                ds = []
                for r in roots:
                    _, _, _, d = bvh.find_nearest(r)
                    if d is not None:
                        ds.append(d)
                if ds:
                    ds.sort()
                    med = ds[len(ds) // 2]
                    if med < best_med:
                        best_med = med
                        best_ob = cand
            return best_ob
    if slot in _HEAD_SLOTS or slot == "fur head":
        hm = head_mesh()
        if hm is not None and hm.data.uv_layers:
            return hm
    if not skin_bvhs:
        return head_mesh()
    if len(skin_bvhs) == 1:
        return skin_bvhs[0][0]
    cv = ob.data
    pos = cv.attributes["position"].data
    nc = len(cv.curves)
    if nc == 0:
        return skin_bvhs[0][0]
    step = max(1, nc // 32)
    roots = [pos[cv.curves[i].first_point_index].vector.copy() for i in range(0, nc, step)]
    best_ob = skin_bvhs[0][0]
    best_med = float("inf")
    for cand, bvh in skin_bvhs:
        ds = []
        for r in roots:
            _, _, _, d = bvh.find_nearest(r)
            if d is not None:
                ds.append(d)
        if not ds:
            continue
        ds.sort()
        med = ds[len(ds) // 2]
        if med < best_med:
            best_med = med
            best_ob = cand
    return best_ob


def _ensure_rest_position(mesh_ob):
    """Ensure `mesh_ob` carries the `rest_position` point attribute required by
    Blender's `Deform Curves on Surface` Geometry Nodes modifier."""
    me = mesh_ob.data
    if me.attributes.get("rest_position") is None:
        rp = me.attributes.new("rest_position", "FLOAT_VECTOR", "POINT")
        rp.data.foreach_set("vector", [c for v in me.vertices for c in v.co])


def _deform_on_surface_node_group():
    name = "Deform Curves on Surface"
    ng = bpy.data.node_groups.get(name)
    if ng is None:
        ng = bpy.data.node_groups.new(name, "GeometryNodeTree")
        ng.interface.new_socket("Geometry", in_out="INPUT", socket_type="NodeSocketGeometry")
        ng.interface.new_socket("Geometry", in_out="OUTPUT", socket_type="NodeSocketGeometry")
        gin = ng.nodes.new("NodeGroupInput")
        gout = ng.nodes.new("NodeGroupOutput")
        deform = ng.nodes.new("GeometryNodeDeformCurvesOnSurface")
        gin.location = (-200, 0)
        deform.location = (0, 0)
        gout.location = (200, 0)
        ng.links.new(gin.outputs[0], deform.inputs[0])
        ng.links.new(deform.outputs[0], gout.inputs[0])
    return ng


def _evaluated_head(head):
    depsgraph = bpy.context.evaluated_depsgraph_get()
    ev = head.evaluated_get(depsgraph)
    me = ev.to_mesh()
    me.calc_loop_triangles()
    return ev, me, ev.matrix_world.copy()


def _nearest_surface_hit(bvh, tri_normals, root, strand_dir):
    """Nearest triangle hit `(loc, idx)` with outward-normal eyelid preference:
    when `strand_dir` is known, prefer a triangle within 5 mm whose face normal
    agrees with the strand's growth direction (`n.dot(dir) >= -0.25`) if it is
    within 2 mm of the unconstrained nearest hit."""
    loc, _, idx, dist = bvh.find_nearest(root)
    if idx is None or strand_dir is None:
        return loc, idx
    best_fwd = None
    for h_loc, _, h_idx, h_dist in bvh.find_nearest_range(root, 0.005):
        if tri_normals[h_idx].dot(strand_dir) >= -0.25:
            if best_fwd is None or h_dist < best_fwd[2]:
                best_fwd = (h_loc, h_idx, h_dist)
    if best_fwd is not None and best_fwd[2] <= dist + 0.002:
        return best_fwd[0], best_fwd[1]
    return loc, idx


def _ensure_unique_surface_uv_map(mesh_ob):
    """Create (or reuse) a non-overlapping per-triangle UV map `SixNG_FurUV` on
    `mesh_ob` so Blender's `Deform Curves on Surface` binds every strand root to
    its exact underlying clothing triangle even when the garment's artwork UV0
    overlaps across left/right symmetry or UDIM tiles."""
    name = "SixNG_FurUV"
    me = mesh_ob.data
    layer = me.uv_layers.get(name)
    if layer is not None:
        return layer.name
    layer = me.uv_layers.new(name=name)
    polys = me.polygons
    n_polys = len(polys)
    if n_polys == 0:
        return layer.name
    # Pack each triangle (or polygon fan) into its own disjoint grid cell.
    grid_n = max(1, int(math.ceil(math.sqrt((n_polys + 1) / 2.0))))
    flat_uv = [0.0] * (len(me.loops) * 2)
    for pi, poly in enumerate(polys):
        a, b, c = packed_tri_uvs(pi, grid_n)
        lids = poly.loop_indices
        k = len(lids)
        if k == 3:
            corners = (a, b, c)
        else:
            corners = []
            for i in range(k):
                t = i / max(1, k - 1)
                corners.append((a[0] + (b[0] - a[0]) * t, a[1] + (c[1] - a[1]) * (1.0 - t)))
        for li, uv in zip(lids, corners):
            flat_uv[2 * li] = uv[0]
            flat_uv[2 * li + 1] = uv[1]
    layer.data.foreach_set("uv", flat_uv)
    return layer.name


def surface_uvs(ob, head, rest_space=False, uv_layer_name=None):
    """The surface mesh's UV under each strand root. Uses rest-space coordinates
    when `rest_space=True` (matching `rest_position` for `Deform Curves on Surface`),
    or evaluated world-space coordinates otherwise."""
    if rest_space:
        me = head.data
        me.calc_loop_triangles()
        tris = me.loop_triangles
        verts = [v.co.copy() for v in me.vertices]
        bvh = BVHTree.FromPolygons(verts, [t.vertices[:] for t in tris])
        tri_normals = [(verts[t.vertices[1]] - verts[t.vertices[0]]).cross(verts[t.vertices[2]] - verts[t.vertices[0]]).normalized() for t in tris]
        uvl = (me.uv_layers[uv_layer_name] if uv_layer_name else me.uv_layers[0]).data
        cv = ob.data
        pos = cv.attributes["position"].data
        out = []
        for c in cv.curves:
            r0 = pos[c.first_point_index].vector
            sdir = None
            if c.points_length > 1:
                d = pos[c.first_point_index + 1].vector - r0
                if d.length_squared > 1e-10:
                    sdir = d.normalized()
            loc, idx = _nearest_surface_hit(bvh, tri_normals, r0, sdir)
            if idx is None:
                out += (0.0, 0.0)
                continue
            t = tris[idx]
            vs = [verts[v] for v in t.vertices]
            us = [Vector((uvl[lp].uv.x, uvl[lp].uv.y, 0.0)) for lp in t.loops]
            uv = barycentric_transform(loc, *vs, *us)
            out += (uv.x, uv.y)
        return out
    ev, me, mw = _evaluated_head(head)
    try:
        tris = me.loop_triangles
        verts = [mw @ v.co for v in me.vertices]
        bvh = BVHTree.FromPolygons(verts, [t.vertices[:] for t in tris])
        tri_normals = [(verts[t.vertices[1]] - verts[t.vertices[0]]).cross(verts[t.vertices[2]] - verts[t.vertices[0]]).normalized() for t in tris]
        uvl = (me.uv_layers[uv_layer_name] if uv_layer_name else me.uv_layers[0]).data
        cv = ob.data
        pos = cv.attributes["position"].data
        out = []
        for c in cv.curves:
            r0 = ob.matrix_world @ pos[c.first_point_index].vector
            sdir = None
            if c.points_length > 1:
                d = (ob.matrix_world @ pos[c.first_point_index + 1].vector) - r0
                if d.length_squared > 1e-10:
                    sdir = d.normalized()
            loc, idx = _nearest_surface_hit(bvh, tri_normals, r0, sdir)
            if idx is None:
                out += (0.0, 0.0)
                continue
            t = tris[idx]
            vs = [verts[v] for v in t.vertices]
            us = [Vector((uvl[lp].uv.x, uvl[lp].uv.y, 0.0)) for lp in t.loops]
            uv = barycentric_transform(loc, *vs, *us)
            out += (uv.x, uv.y)
        return out
    finally:
        ev.to_mesh_clear()


def uv_misplacement(ob, head, layer, uv, samples=100, rest_space=False):
    """Median distance (metres) from sample strand roots to the surface point
    their UV names in `layer`; large where the UV set overlaps itself."""
    if rest_space:
        me = head.data
        me.calc_loop_triangles()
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
            root = pos[cv.curves[i].first_point_index].vector
            for q, vs, x0, x1, y0, y1 in tris:
                if x0 <= u.x <= x1 and y0 <= u.y <= y1 and intersect_point_tri_2d(u, q[0], q[1], q[2]):
                    at = barycentric_transform(u.to_3d(), *[w.to_3d() for w in q], *[me.vertices[v].co for v in vs])
                    d.append((at - root).length)
                    break
            else:
                d.append(float("inf"))
        d.sort()
        return d[len(d) // 2] if d else float("inf")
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
    return pick_bone_name(ex, set(arm.data.bones.keys()))


def attach(made, surface_deform=True, arm=None):
    if arm is None:
        arm = resolve_target_armature()
    arm_bones = set(arm.data.bones.keys()) if arm is not None else set()
    skin_bvhs = [(o, _rest_mesh_bvh(o)) for o in _skin_mesh_candidates(arm)]

    piece_meta = []
    for ob, ex in made:
        named = [b for b in ex.get("bones", []) if b in arm_bones]
        surf = _pick_surface_mesh(ob, ex, skin_bvhs)
        slot = (ex.get("slot") or "").lower()
        want_deform = is_surface_deform_piece(ex, named, arm_bones)
        deform = bool(surface_deform and surf is not None and want_deform and (arm is not None or slot in _FACIAL_HAIR_SLOTS))
        piece_meta.append((ob, ex, surf, deform))

    for ob, ex, surf, deform in piece_meta:
        if deform and surf is not None:
            # Facial hair (`brows`, `lashes`, `beard`), multi-bone animal fur,
            # and body hair: parent to the surface mesh in rest space and let
            # `Deform Curves on Surface` follow shape keys and bone poses.
            ob.parent = surf
            ob.parent_type = "OBJECT"
            ob.matrix_parent_inverse = Matrix.Identity(4)
            ob.matrix_basis = Matrix.Identity(4)
            continue
        if arm is not None:
            bone = pick_bone_name(ex, arm_bones)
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

    deform_ng = None
    for ob, ex, surf, deform in piece_meta:
        if surf is not None:
            ob.data.surface = surf
            layers = surf.data.uv_layers
            n = ex.get("head_uv_set")
            uv = None
            if n is not None and n < len(layers) and "root_uv" in ob.data.attributes:
                # the game's own root UVs, in the surface UV set they belong to
                # (glTF TEXCOORD_n comes in as the n-th UV map), unless that
                # set overlaps itself where the strands grow (some lashes):
                # then a UV does not name one place on the surface
                uv = [0.0] * (2 * len(ob.data.curves))
                ob.data.attributes["root_uv"].data.foreach_get("vector", uv)
                if uv_misplacement(ob, surf, layers[n].name, uv, rest_space=deform) > 0.005:
                    print(f"{ob.name}: its UV set overlaps itself under the roots; using root-projected UVs")
                    uv = None
            if uv is not None:
                ob.data.surface_uv_map = layers[n].name
                add_attr(ob.data, "surface_uv_coordinate", "FLOAT2", "CURVE", uv)
            else:
                chosen_layer = layers[0].name if len(layers) > 0 else None
                use_unique = chosen_layer is None or (deform and is_garment_fur_piece(ex))
                projected = None if use_unique else surface_uvs(ob, surf, rest_space=deform, uv_layer_name=chosen_layer)
                if use_unique or (deform and uv_misplacement(ob, surf, chosen_layer, projected, rest_space=True) > 0.005):
                    # Clothing artwork UV0 routinely mirrors left/right or uses UDIM
                    # tiles, which breaks Blender's `Deform Curves on Surface` lookup:
                    # bind garment fur through a disjoint per-triangle UV map instead
                    # (leaving the mesh's active artwork `UVMap` untouched).
                    chosen_layer = _ensure_unique_surface_uv_map(surf)
                    projected = surface_uvs(ob, surf, rest_space=deform, uv_layer_name=chosen_layer)
                ob.data.surface_uv_map = chosen_layer
                add_attr(ob.data, "surface_uv_coordinate", "FLOAT2", "CURVE", projected)
            if deform:
                _ensure_rest_position(surf)
                if deform_ng is None:
                    deform_ng = _deform_on_surface_node_group()
                mod = ob.modifiers.get("Deform Curves on Surface") or ob.modifiers.new("Deform Curves on Surface", "NODES")
                mod.node_group = deform_ng


def _follow_sim_guides_node_group(sim_ob):
    """Geometry Nodes group that transfers per-CV `(pos - rest_pos)` deltas
    from Cloth-simulated guide polyline mesh `sim_ob` onto dense Hair Curves
    using precomputed `sim_g0`/`sim_g1`/`sim_g2` indices and `sim_w` weights."""
    name = f"SixNG Follow Sim Guides ({sim_ob.name})"
    ng = bpy.data.node_groups.get(name)
    if ng is not None:
        bpy.data.node_groups.remove(ng)
    ng = bpy.data.node_groups.new(name, "GeometryNodeTree")
    ng.interface.new_socket("Geometry", in_out="INPUT", socket_type="NodeSocketGeometry")
    ng.interface.new_socket("Geometry", in_out="OUTPUT", socket_type="NodeSocketGeometry")

    gin = ng.nodes.new("NodeGroupInput")
    gout = ng.nodes.new("NodeGroupOutput")
    obj_info = ng.nodes.new("GeometryNodeObjectInfo")
    obj_info.transform_space = "ORIGINAL"
    obj_info.inputs["Object"].default_value = sim_ob

    pos_node = ng.nodes.new("GeometryNodeInputPosition")
    rest_attr = ng.nodes.new("GeometryNodeInputNamedAttribute")
    rest_attr.data_type = "FLOAT_VECTOR"
    rest_attr.inputs["Name"].default_value = "rest_pos"

    delta_sub = ng.nodes.new("ShaderNodeVectorMath")
    delta_sub.operation = "SUBTRACT"
    ng.links.new(pos_node.outputs["Position"], delta_sub.inputs[0])
    ng.links.new(rest_attr.outputs[0], delta_sub.inputs[1])

    w_attr = ng.nodes.new("GeometryNodeInputNamedAttribute")
    w_attr.data_type = "FLOAT_VECTOR"
    w_attr.inputs["Name"].default_value = "sim_w"
    sep = ng.nodes.new("ShaderNodeSeparateXYZ")
    ng.links.new(w_attr.outputs[0], sep.inputs["Vector"])

    scaled = []
    for idx_name, comp_name in (("sim_g0", "X"), ("sim_g1", "Y"), ("sim_g2", "Z")):
        idx_attr = ng.nodes.new("GeometryNodeInputNamedAttribute")
        idx_attr.data_type = "INT"
        idx_attr.inputs["Name"].default_value = idx_name

        samp = ng.nodes.new("GeometryNodeSampleIndex")
        samp.data_type = "FLOAT_VECTOR"
        samp.domain = "POINT"
        ng.links.new(obj_info.outputs["Geometry"], samp.inputs["Geometry"])
        ng.links.new(delta_sub.outputs["Vector"], samp.inputs["Value"])
        ng.links.new(idx_attr.outputs[0], samp.inputs["Index"])

        mul = ng.nodes.new("ShaderNodeVectorMath")
        mul.operation = "SCALE"
        ng.links.new(samp.outputs["Value"], mul.inputs[0])
        ng.links.new(sep.outputs[comp_name], mul.inputs["Scale"])
        scaled.append(mul)

    add01 = ng.nodes.new("ShaderNodeVectorMath")
    add01.operation = "ADD"
    ng.links.new(scaled[0].outputs["Vector"], add01.inputs[0])
    ng.links.new(scaled[1].outputs["Vector"], add01.inputs[1])

    add012 = ng.nodes.new("ShaderNodeVectorMath")
    add012.operation = "ADD"
    ng.links.new(add01.outputs["Vector"], add012.inputs[0])
    ng.links.new(scaled[2].outputs["Vector"], add012.inputs[1])

    set_pos = ng.nodes.new("GeometryNodeSetPosition")
    ng.links.new(gin.outputs["Geometry"], set_pos.inputs["Geometry"])
    ng.links.new(add012.outputs["Vector"], set_pos.inputs["Offset"])
    ng.links.new(set_pos.outputs["Geometry"], gout.inputs["Geometry"])
    return ng


def _ensure_collision_on_character(arm):
    """Enable Blender Collision physics on the character's head/body meshes so
    Cloth-simulated hair guides collide against the head, neck, and torso."""
    added = []
    for ob in _skin_mesh_candidates(arm):
        if any(m.type == "COLLISION" for m in ob.modifiers):
            continue
        mod = ob.modifiers.new("Collision", "COLLISION")
        col = getattr(ob, "collision", None) or getattr(mod, "settings", None)
        if col is not None:
            if hasattr(col, "thickness_outer"):
                col.thickness_outer = 0.002
            if hasattr(col, "thickness_inner"):
                col.thickness_inner = 0.002
            if hasattr(col, "cloth_friction"):
                col.cloth_friction = 15.0
        added.append(ob)
    return added


def _build_sim_guide_mesh(dense_ob, guide_ob, sim_coll, ribbon_width=0.002):
    """Create or rebuild `<dense_ob.name>_sim_guides`, a pinned thin quad-ribbon
    MESH with Cloth physics sharing `dense_ob`'s parent bone/object space.
    Thin quad ribbons (2 mm default) give Blender's Cloth collision BVH real
    faces so simulated guides collide cleanly against head/body meshes."""
    gcv = guide_ob.data
    n_guide = len(gcv.curves)
    if n_guide == 0:
        return None, [], 0
    k_guide = gcv.curves[0].points_length
    if k_guide < 2 or any(c.points_length != k_guide for c in gcv.curves):
        return None, [], 0

    gpos_attr = gcv.attributes["position"].data
    n_verts = n_guide * k_guide
    flat = [0.0] * (n_verts * 3)
    gpos_attr.foreach_get("vector", flat)

    # Convert guide points into `dense_ob`'s local space if their transforms differ.
    xf = dense_ob.matrix_world.inverted() @ guide_ob.matrix_world
    is_ident = all(abs(xf[r][c] - (1.0 if r == c else 0.0)) < 1e-5 for r in range(4) for c in range(4))
    guide_strands = []
    guide_roots = []
    for g in range(n_guide):
        strand = []
        for j in range(k_guide):
            idx = (g * k_guide + j) * 3
            v = Vector((flat[idx], flat[idx + 1], flat[idx + 2]))
            if not is_ident:
                v = xf @ v
            t = (v.x, v.y, v.z)
            strand.append(t)
            if j == 0:
                guide_roots.append(t)
        guide_strands.append(strand)

    verts, faces = build_sim_guide_ribbon_geometry(guide_strands, width=ribbon_width)

    sim_name = f"{dense_ob.name}_sim_guides"
    old = bpy.data.objects.get(sim_name)
    if old is not None:
        old_data = old.data
        bpy.data.objects.remove(old, do_unlink=True)
        if old_data is not None and old_data.users == 0:
            bpy.data.meshes.remove(old_data)

    me = bpy.data.meshes.new(sim_name)
    me.from_pydata(verts, [], faces)
    me.update()

    rest_attr = me.attributes.new("rest_pos", "FLOAT_VECTOR", "POINT")
    rest_attr.data.foreach_set("vector", [c for v in verts for c in v])

    sim_ob = bpy.data.objects.new(sim_name, me)
    sim_coll.objects.link(sim_ob)
    sim_ob.parent = dense_ob.parent
    sim_ob.parent_type = dense_ob.parent_type
    if dense_ob.parent_type == "BONE":
        sim_ob.parent_bone = dense_ob.parent_bone
    sim_ob.matrix_parent_inverse = dense_ob.matrix_parent_inverse.copy()
    sim_ob.matrix_basis = dense_ob.matrix_basis.copy()

    pin_vg = sim_ob.vertex_groups.new(name="Pin")
    pin_w = compute_pin_weights(k_guide)
    for g in range(n_guide):
        base = g * k_guide * 2
        for j, w in enumerate(pin_w):
            if w > 0.0:
                pin_vg.add([base + 2 * j, base + 2 * j + 1], w, "REPLACE")

    cloth_mod = sim_ob.modifiers.new("Cloth", "CLOTH")
    cs = cloth_mod.settings
    cs.vertex_group_mass = "Pin"
    cs.mass = 0.08
    cs.tension_stiffness = 15.0
    cs.compression_stiffness = 15.0
    cs.bending_stiffness = 2.0
    cs.air_damping = 1.5
    cs.quality = 5
    cloth_mod.collision_settings.use_collision = True
    cloth_mod.collision_settings.distance_min = 0.001

    # Keep `hide_viewport = False` so Blender's depsgraph always steps Cloth
    # during animation playback, while hiding the wireframe guide mesh from
    # renders and normal viewport display (`hide_set(True)`).
    sim_ob.hide_render = True
    sim_ob.display_type = "WIRE"
    try:
        sim_ob.hide_set(True)
    except Exception:
        pass
    return sim_ob, guide_roots, k_guide


def setup_hair_physics(made, arm=None):
    """Wire opt-in Cloth Guide physics for eligible dense hair pieces in `made`.
    Creates pinned Cloth guide polyline meshes in the `hair sim` collection,
    enables Collision on character head/body meshes, and adds a Geometry Nodes
    `Follow Sim Guides` modifier on each eligible Hair Curves object."""
    if not made:
        return []
    ob_by_name = {ob.name: (ob, ex) for ob, ex in made}
    # Also allow pairing against guide curves already in the scene (e.g. Case B re-bind
    # when only dense Hair Curves were selected).
    for o in bpy.data.objects:
        if o.type == "CURVES" and o.name not in ob_by_name and (o.name.endswith("_guides") or o.get("guides")):
            props = {k: o[k] for k in o.keys() if not k.startswith("_")}
            ob_by_name[o.name] = (o, extract_extras_from_custom_props(props))

    pairs = pair_dense_with_guides([(name, ex) for name, (_, ex) in ob_by_name.items()])
    if not pairs:
        return []

    sim_coll = _ensure_sim_collection()
    wired = []

    for dense_ob, ex in made:
        guide_name = pairs.get(dense_ob.name)
        if not guide_name or guide_name not in ob_by_name:
            continue
        dcv = dense_ob.data
        n_dense = len(dcv.curves)
        if n_dense == 0:
            continue
        k_dense = dcv.curves[0].points_length
        if not is_physics_eligible_piece(ex, k_dense, True):
            continue
        if any(c.points_length != k_dense for c in dcv.curves):
            continue

        guide_ob, _ = ob_by_name[guide_name]
        sim_ob, guide_roots, k_guide = _build_sim_guide_mesh(dense_ob, guide_ob, sim_coll)
        if sim_ob is None:
            continue

        dpos = [0.0] * (n_dense * k_dense * 3)
        dcv.attributes["position"].data.foreach_get("vector", dpos)
        dense_roots = [
            (dpos[s * k_dense * 3], dpos[s * k_dense * 3 + 1], dpos[s * k_dense * 3 + 2])
            for s in range(n_dense)
        ]
        dense_clumps = None
        if "clump" in dcv.attributes and len(dcv.attributes["clump"].data) == n_dense:
            dense_clumps = [0] * n_dense
            dcv.attributes["clump"].data.foreach_get("value", dense_clumps)

        g0, g1, g2, weights = compute_guide_bindings(
            dense_roots, dense_clumps, guide_roots, k_dense, k_guide, vert_stride=2
        )
        add_attr(dcv, "sim_g0", "INT", "POINT", g0)
        add_attr(dcv, "sim_g1", "INT", "POINT", g1)
        add_attr(dcv, "sim_g2", "INT", "POINT", g2)
        w_at = dcv.attributes.get("sim_w") or dcv.attributes.new("sim_w", "FLOAT_VECTOR", "CURVE")
        w_at.data.foreach_set("vector", weights)

        mod = dense_ob.modifiers.get("Follow Sim Guides") or dense_ob.modifiers.new("Follow Sim Guides", "NODES")
        mod.node_group = _follow_sim_guides_node_group(sim_ob)
        wired.append((dense_ob, sim_ob))

    if wired:
        _ensure_collision_on_character(arm)
        bpy.context.view_layer.update()
    return wired


def import_and_attach_hair_files(hair_paths, *, surface_deform=True, physics=False, arm=None):
    """Build hair curves from `.hair.glb` files and attach to `arm` (or active/selected character)."""
    if arm is None:
        arm = resolve_target_armature()
    made = [m for h in hair_paths for m in build(h)]
    coll, guides = _ensure_hair_collections()
    for ob, ex in made:
        target = guides if ex.get("guides") else coll
        if ob.name not in target.objects:
            target.objects.link(ob)
    attach(made, surface_deform=surface_deform, arm=arm)
    if physics:
        setup_hair_physics(made, arm=arm)
    for ob, ex in made:
        ob.hide_render = ob.hide_viewport = bool(ex.get("guides"))
    return made


def process_in_scene_hair(*, surface_deform=True, physics=False, arm=None):
    """Case A (convert imported `.hair.glb` line-strip meshes) or Case B (re-bind existing `CURVES`)."""
    if arm is None:
        arm = resolve_target_armature()
    raw_meshes = _find_imported_hair_meshes()
    if raw_meshes:
        coll, guides = _ensure_hair_collections()
        made = []
        for mesh_ob in raw_meshes:
            res = convert_imported_hair_mesh(mesh_ob)
            if res is None:
                continue
            ob, ex = res
            target = guides if ex.get("guides") else coll
            if ob.name not in target.objects:
                target.objects.link(ob)
            made.append((ob, ex))
        if made:
            attach(made, surface_deform=surface_deform, arm=arm)
            if physics:
                setup_hair_physics(made, arm=arm)
            for ob, ex in made:
                ob.hide_render = ob.hide_viewport = bool(ex.get("guides"))
        return "convert_meshes", made

    curves = _find_scene_hair_curves(arm)
    if curves:
        made = []
        for ob in curves:
            props = {k: ob[k] for k in ob.keys() if not k.startswith("_")}
            ex = extract_extras_from_custom_props(props)
            made.append((ob, ex))
        attach(made, surface_deform=surface_deform, arm=arm)
        if physics:
            setup_hair_physics(made, arm=arm)
        return "rebind_curves", made

    return "none", []


def main(argv):
    opts = parse_args(argv)
    if opts["model"]:
        bpy.ops.import_scene.gltf(filepath=opts["model"])
    arm = resolve_target_armature(opts["armature"])

    if opts["hair"]:
        made = import_and_attach_hair_files(
            opts["hair"],
            surface_deform=opts["surface_deform"],
            physics=opts["physics"],
            arm=arm,
        )
    else:
        raw_meshes = _find_imported_hair_meshes()
        curves = _find_scene_hair_curves(arm)
        action = select_in_scene_hair_mode(raw_meshes, curves, interactive=not bpy.app.background)
        if action in ("convert_meshes", "rebind_curves"):
            action, made = process_in_scene_hair(
                surface_deform=opts["surface_deform"],
                physics=opts["physics"],
                arm=arm,
            )
            print(f"hair curves ({action}): {len(made)} objects")
        elif action == "pick_file":
            bpy.ops.sixng.import_hair_curves("INVOKE_DEFAULT")
            return
        else:
            raise SystemExit(
                "usage: blender --python blender_hair_curves.py -- <hair.glb> [<hair.glb> ...] "
                "[--model <model.glb>] [--armature <name>] [--save <file.blend>] [--no-surface-deform] [--physics]"
            )

    strands = sum(len(ob.data.curves) for ob, ex in made if not ex.get("guides"))
    print(f"hair curves: {len(made)} objects, {strands} strands")
    if opts["save"]:
        bpy.ops.wm.save_as_mainfile(filepath=opts["save"])


_REGISTERED_CLASSES = ()


def _define_ui_classes():
    from bpy.props import BoolProperty, StringProperty
    from bpy.types import Operator, Panel, PropertyGroup
    from bpy_extras.io_utils import ImportHelper

    class SIXNGHairSettings(PropertyGroup):
        surface_deform: BoolProperty(
            name="Deform Curves on Surface",
            default=True,
            description="Bind facial hair, garment fur, and body hair to the mesh surface for shape keys and posing",
        )
        enable_physics: BoolProperty(
            name="Enable Hair Physics (Cloth Guides)",
            default=False,
            description=(
                "Convert long hair guides into pinned Cloth simulation meshes, enable Collision on the character, "
                "and deform dense Hair Curves from the simulated guides via Geometry Nodes"
            ),
        )

    class SIXNG_OT_import_hair_curves(Operator, ImportHelper):
        bl_idname = "sixng.import_hair_curves"
        bl_label = "Import & Attach Hair (.hair.glb)"
        bl_description = "Import a SixNG .hair.glb file and attach hair/fur curves to the selected character"
        bl_options = {"REGISTER", "UNDO"}
        filename_ext = ".glb"
        filter_glob: StringProperty(default="*.glb;*.hair.glb", options={"HIDDEN"})

        def execute(self, context):
            p = context.scene.sixng_hair_settings
            try:
                made = import_and_attach_hair_files(
                    [self.filepath],
                    surface_deform=p.surface_deform,
                    physics=p.enable_physics,
                )
            except Exception as exc:
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}
            strands = sum(len(ob.data.curves) for ob, ex in made if not ex.get("guides"))
            self.report({"INFO"}, f"Attached {len(made)} hair objects ({strands} strands)")
            return {"FINISHED"}

    class SIXNG_OT_attach_scene_hair(Operator):
        bl_idname = "sixng.attach_scene_hair"
        bl_label = "Convert / Re-bind In-Scene Hair"
        bl_description = "Convert already-imported .hair.glb line meshes to Curves or re-bind existing Hair Curves to the selected character"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context):
            p = context.scene.sixng_hair_settings
            try:
                action, made = process_in_scene_hair(
                    surface_deform=p.surface_deform,
                    physics=p.enable_physics,
                )
            except Exception as exc:
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}
            if not made:
                self.report({"WARNING"}, "No imported .hair.glb meshes or Hair Curves found; use 'Import & Attach Hair (.hair.glb)'")
                return {"CANCELLED"}
            self.report({"INFO"}, f"Hair {action}: {len(made)} objects attached")
            return {"FINISHED"}

    class SIXNG_PT_hair_curves(Panel):
        bl_label = "Hair Curves"
        bl_idname = "SIXNG_PT_hair_curves"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "SixNG"

        def draw(self, context):
            layout = self.layout
            p = context.scene.sixng_hair_settings
            layout.prop(p, "surface_deform")
            layout.prop(p, "enable_physics")
            layout.separator()
            layout.operator("sixng.import_hair_curves", icon="IMPORT")
            layout.operator("sixng.attach_scene_hair", icon="CURVES")

    return (SIXNGHairSettings, SIXNG_OT_import_hair_curves, SIXNG_OT_attach_scene_hair, SIXNG_PT_hair_curves)


def register():
    global _REGISTERED_CLASSES
    from bpy.props import PointerProperty

    unregister()
    classes = _define_ui_classes()
    for cls in classes:
        bpy.utils.register_class(cls)
    bpy.types.Scene.sixng_hair_settings = PointerProperty(type=classes[0])
    _REGISTERED_CLASSES = classes


def unregister():
    global _REGISTERED_CLASSES
    if hasattr(bpy.types.Scene, "sixng_hair_settings"):
        del bpy.types.Scene.sixng_hair_settings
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
        if bpy is not None and not bpy.app.background:
            register()
        main(list(ARGS))
