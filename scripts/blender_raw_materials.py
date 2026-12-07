"""Build reusable Blender shader node groups directly on SixNG raw textures.

    blender --background --python scripts/blender_raw_materials.py -- \\
        [model.glb] [--raw-dir <raw_textures>] [--keep-baked-albedo] \\
        [--no-directx-flip] [--materials <regex>] \\
        [--save out.blend] [--export-glb out.glb]

Reads `<model_dir>/raw_textures/manifest.json` (written by `sixng ... --raw-textures`
or GUI `+Raw tex`) together with GLB material `extras` and rewires materials to
reusable SixNG Raw PBR shader node groups that unpack untouched game channels
directly in Blender (Cycles & EEVEE):

- `SixNG_Raw_StandardPBR` (`standard*`, `ped_standard*`, `prop_*`,
  `weapon_standard*`, `standard_2lyr*`): raw `speculartex` (`R` = Metallic,
  `G` = Linear Roughness, ignoring `B`/`A`) + `bumptex` DirectX green-flip
  (`1 - G`).
- `SixNG_Raw_MUV` (`ped_standard_muv*`): raw `Asset.Material` (`muv_pbr_spec`,
  `R` = Metallic, `G` = Roughness) when present, otherwise curvature/wear
  `speculartex` (`G` curvature Overlay, `B` Linear Light) + `speculartex2.G`
  roughness modulation + `bumptex` DirectX green-flip.
- `SixNG_Raw_PedSkin` (`ped_standard_skin`, `ped_standard_head`): raw
  `speculartex` (`R` translucency -> Subsurface Weight, `G` roughness, `B` AO
  scaled by `occlusion_strength`), dielectric F0 -> `Specular IOR Level`
  (`F0 / 0.08`), and `bumptex` DirectX green-flip.
- `SixNG_Raw_PedEye` (`ped_standard_eye`, `ped_standard_eye_cap*`): raw
  `speculartex.G` roughness, `Metallic = 0` and cornea `IOR = 1.376` on eyes
  (`R = Metallic`, `G = Roughness` on eye caps / tear meniscus), plus `bumptex`
  DirectX green-flip.

Options:
    <model.glb>           Optional path to a SixNG GLB exported with
                          `--raw-textures`. If omitted inside Blender, updates
                          materials already present in the current scene.
    --raw-dir <dir>       Explicit path to `raw_textures/` (defaults to
                          `<model_dir>/raw_textures`, or auto-detected from
                          loaded image paths / current `.blend` directory).
    --keep-baked-albedo   Keep the GLB's already-baked Base Color texture
                          (fabric presets, tattoos, skin overlays) while wiring
                          raw spec/normal/SSS/AO/MUV node groups on top.
    --no-directx-flip     Leave normal map green channel unflipped (default:
                          flip `1 - G` from DirectX to OpenGL tangent space).
    --materials <regex>   Only rewire materials whose name matches this regex.
    --save <path>         Save the resulting Blender scene as a `.blend` file.
    --export-glb <path>   Export the scene back to `.glb`.

Run from Blender's Scripting tab as well: leave `ARGS` empty to rewire materials
in the open scene, or set `ARGS` below (e.g. `["character.glb"]`).
"""

from __future__ import annotations

import json
import os
import re
import struct
import sys
from pathlib import Path
from typing import Any

try:
    import bpy
except ImportError:  # allow pure-Python unit tests outside Blender
    bpy = None  # type: ignore[assignment]

# When run from Blender's Scripting tab: e.g. ["character.glb"] or ["--keep-baked-albedo"]
ARGS: list[str] = []

GROUP_STANDARD_PBR = "SixNG_Raw_StandardPBR"
GROUP_MUV = "SixNG_Raw_MUV"
GROUP_PED_SKIN = "SixNG_Raw_PedSkin"
GROUP_PED_EYE = "SixNG_Raw_PedEye"

# Verified shader-name hashes from SixNG (`material.rs`, `skinspec.rs`, `fabric.rs`).
SKIN_SHADER_HASHES: frozenset[str] = frozenset(
    {
        "210fbc6a",  # ped_standard_skin
        "8d69edab",  # ped_standard_lod_skin
        "379efcef",  # ped_standard_head
        "3f0e68ce",  # ped_standard_lod_head
    }
)

EYE_SHADER_HASHES: frozenset[str] = frozenset(
    {
        "89a1cf72",  # ped_standard_eye
        "f4c84517",  # ped_standard_lod_eye
    }
)

EYE_CAP_SHADER_HASHES: frozenset[str] = frozenset(
    {
        "b6eb4f9a",  # ped_standard_eye_cap
        "0b220a0d",  # ped_standard_eye_cap / tear meniscus
        "e5a562a0",  # ped_standard_lod_eye_cap
    }
)

MUV_SHADER_HASHES: frozenset[str] = frozenset(
    {
        "d5ed50f4",  # ped_standard_muv
        "dd5f5fb4",  # ped_standard_muv_secmo
        "73055d06",  # ped_standard_muv_blendshape
        "ea8d09d0",  # ped_standard_lod_muv
        "c78a3e26",  # ped_standard_muv_cutout
        "6f3c7994",  # ped_standard_muv_cutout_secmo
        "6bbcfeda",  # ped_standard_lod_muv_cutout
        "1df84fef",  # ped_standard_muv_blendshape_cutout
        "1c43a65b",  # ped_standard_muv_alpha
        "10cdeb80",  # ped_standard_muv_alpha_secmo
        "9880a0c9",  # ped_standard_muv_alpha_blendshape
        "ff74d1ad",  # ped_standard_lod_muv_alpha
    }
)

MUV_CUTOUT_OR_ALPHA_HASHES: frozenset[str] = frozenset(
    {
        "c78a3e26",
        "6f3c7994",
        "6bbcfeda",
        "1df84fef",
        "1c43a65b",
        "10cdeb80",
        "9880a0c9",
        "ff74d1ad",
    }
)

# Canonical texture parameter hashes (`export.rs` / `material.rs`).
PARAM_HASH_TO_SLOT: dict[str, str] = {
    "c8e8c282": "diffusetex",
    "c6f46e79": "speculartex",
    "739e3d0d": "speculartex2",
    "1e77bf4c": "bumptex",
    "2bb2ede8": "lyr0materialatex",
    "9a0a8286": "emissivetex",
}

# Known engine-default placeholder / stub hashes never usable as real detail maps.
PLACEHOLDER_HASHES: frozenset[str] = frozenset(
    {
        "5d7a3a87cc19967d",  # missing / null sentinel
        "2e67967223889f9d",  # DONTDEDUPE placeholder
        "d2288f458ac8c7e2",  # DONTDEDUPE placeholder
    }
)

_SHADER_NAME_RE = re.compile(r"shader_?(\d+)_([0-9a-fA-F]{8})(?:\.\d+)?$")
_MUV_MR_URI_RE = re.compile(r"([0-9a-fA-F]{16})_muv_mr\.png$", re.IGNORECASE)


# ---------------------------------------------------------------------------
# CLI parsing
# ---------------------------------------------------------------------------


def parse_args(argv: list[str]) -> dict[str, Any]:
    """Parse CLI arguments after `--` (or `ARGS` in Blender's Scripting tab)."""
    opts: dict[str, Any] = {
        "model": None,
        "raw_dir": None,
        "keep_baked_albedo": False,
        "directx_flip": True,
        "materials": None,
        "save": None,
        "export_glb": None,
    }
    it = iter(argv)
    for arg in it:
        if arg == "--raw-dir":
            try:
                opts["raw_dir"] = next(it)
            except StopIteration:
                raise SystemExit("--raw-dir requires a directory path")
        elif arg == "--keep-baked-albedo":
            opts["keep_baked_albedo"] = True
        elif arg == "--no-directx-flip":
            opts["directx_flip"] = False
        elif arg == "--materials":
            try:
                opts["materials"] = next(it)
            except StopIteration:
                raise SystemExit("--materials requires a regex pattern")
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


# ---------------------------------------------------------------------------
# GLB & manifest parsing (pure Python — unit-testable outside Blender)
# ---------------------------------------------------------------------------


def read_glb_json(path: str | Path) -> dict[str, Any]:
    """Read and parse the JSON chunk of a binary `.glb` file."""
    with open(path, "rb") as f:
        header = f.read(20)
        if len(header) < 20 or header[:4] != b"glTF":
            raise ValueError(f"{path}: not a valid binary glTF (.glb) file")
        jlen = struct.unpack_from("<I", header, 12)[0]
        jtype = header[16:20]
        if jtype != b"JSON":
            raise ValueError(f"{path}: first GLB chunk is not JSON")
        raw = f.read(jlen)
    return json.loads(raw.decode("utf-8"))


def strip_blender_dup_suffix(name: str) -> str:
    """Remove Blender's duplicate `.001` / `.002` suffix if present."""
    return re.sub(r"\.\d{3}$", "", name)


def parse_material_key(material_name: str) -> tuple[str | None, int | None, str | None]:
    """Extract `(part, shader_index, shader_hash8)` from a GLB or manifest material name.

    Examples:
    - `'sample_head/shader00_379efcef'` -> `('sample_head', 0, '379efcef')`
    - `'shader_0_379efcef'` -> `(None, 0, '379efcef')`
    - `'shader01_1c43a65b.001'` -> `(None, 1, '1c43a65b')`
    """
    clean = strip_blender_dup_suffix(material_name.strip())
    part: str | None = None
    tail = clean
    if "/" in clean:
        part_raw, tail = clean.rsplit("/", 1)
        part = part_raw.strip().lower() or None
    m = _SHADER_NAME_RE.search(tail)
    if m:
        return part, int(m.group(1)), m.group(2).lower()
    return part, None, None


def normalize_slot_name(slot: str | None, note: str | None = None) -> str | None:
    """Normalize a manifest or GLB texture slot name into canonical keys."""
    if slot:
        low = slot.strip().lower()
        if low in ("muv_pbr_spec", "asset.material", "asset_material", "muv_material"):
            return "muv_pbr_spec"
        if low in ("diffusetex", "diffuse", "albedo", "basecolor"):
            return "diffusetex"
        if low in ("speculartex", "specular", "lyr0materialatex"):
            return "speculartex"
        if low in ("speculartex2", "specular2"):
            return "speculartex2"
        if low in ("bumptex", "bump", "normal", "normaltex"):
            return "bumptex"
        if low in ("emissivetex", "emissive"):
            return "emissivetex"
    if note:
        nlow = note.lower()
        if "muv_pbr_spec" in nlow or "asset.material" in nlow:
            return "muv_pbr_spec"
    return None


def classify_shader_family(
    shader_name: str | None,
    shader_hash: str | None,
    extras: dict[str, Any] | None = None,
) -> tuple[str, bool]:
    """Classify a material into `(family, is_eye_cap)`.

    Returns one of:
    - `("ped_eye", False)` -> `SixNG_Raw_PedEye` (cornea/iris)
    - `("ped_eye", True)` -> `SixNG_Raw_PedEye` (eye cap / tear meniscus)
    - `("ped_skin", False)` -> `SixNG_Raw_PedSkin`
    - `("muv", False)` -> `SixNG_Raw_MUV`
    - `("standard_pbr", False)` -> `SixNG_Raw_StandardPBR`
    """
    ex = extras or {}
    h = (shader_hash or ex.get("shader_name_hash") or "").strip().lower()
    sname = (shader_name or ex.get("shader_name") or "").strip().lower()

    # 1. Eye & eye cap / tear meniscus
    if h in EYE_CAP_SHADER_HASHES or "eye_cap" in sname or "meniscus" in sname:
        return ("ped_eye", True)
    if h in EYE_SHADER_HASHES or "_eye" in sname or "eye_spec" in ex:
        eye_spec = ex.get("eye_spec")
        is_cap = (
            isinstance(eye_spec, dict)
            and str(eye_spec.get("kind", "")).lower() in ("cap", "eye_cap", "meniscus")
        )
        return ("ped_eye", is_cap)

    # 2. Ped skin & head
    if (
        h in SKIN_SHADER_HASHES
        or "_skin" in sname
        or "_head" in sname
        or "skin_spec" in ex
    ):
        return ("ped_skin", False)

    # 3. Ped MUV clothing / novelty masks / jewellery
    if h in MUV_SHADER_HASHES or "_muv" in sname or "ped_tint" in ex:
        return ("muv", False)

    # 4. Standard PBR (`standard*`, `ped_standard*`, `prop_*`, `weapon_standard*`, etc.)
    return ("standard_pbr", False)


def group_name_for_family(family: str) -> str:
    """Return the canonical Blender node-group name for a shader family."""
    return {
        "standard_pbr": GROUP_STANDARD_PBR,
        "muv": GROUP_MUV,
        "ped_skin": GROUP_PED_SKIN,
        "ped_eye": GROUP_PED_EYE,
    }[family]


def load_manifest(manifest_path: str | Path) -> dict[str, Any]:
    """Load `raw_textures/manifest.json` and build fast lookup indices."""
    p = Path(manifest_path)
    with open(p, "r", encoding="utf-8") as f:
        data = json.load(f)
    raw_dir = p.parent
    by_part_mat: dict[tuple[str | None, int | None, str | None], dict[str, list[dict[str, Any]]]] = {}
    by_hash: dict[str, list[dict[str, Any]]] = {}

    for entry in data.get("entries", []):
        if not isinstance(entry, dict):
            continue
        rel_file = entry.get("file")
        if not rel_file:
            continue
        slot = normalize_slot_name(entry.get("slot"), entry.get("note"))
        if slot is None:
            continue
        # Only bind base/raw channel slots (skip tint-mask/tattoo/overlay tiles unless explicitly a base slot).
        cat = str(entry.get("category", "")).lower()
        if cat and cat not in ("base", "misc"):
            continue
        part = entry.get("part")
        part_norm = part.strip().lower() if isinstance(part, str) and part.strip() else None
        mat_raw = entry.get("material")
        _, idx, h8 = parse_material_key(mat_raw) if isinstance(mat_raw, str) else (None, None, None)
        rec = {
            "path": raw_dir / rel_file,
            "file": rel_file,
            "slot": slot,
            "hash": (entry.get("hash") or "").strip().lower() or None,
            "width": entry.get("width"),
            "height": entry.get("height"),
            "note": entry.get("note"),
        }
        key = (part_norm, idx, h8)
        by_part_mat.setdefault(key, {}).setdefault(slot, []).append(rec)
        if rec["hash"]:
            by_hash.setdefault(rec["hash"], []).append(rec)

    return {
        "raw_dir": raw_dir,
        "entries": data.get("entries", []),
        "by_part_mat": by_part_mat,
        "by_hash": by_hash,
    }


def _pick_best_file(candidates: list[dict[str, Any]], require_exists: bool) -> Path | None:
    """Prefer `.png` over `.dds` when both exist (Blender decodes PNG universally)."""
    if not candidates:
        return None

    def rank(rec: dict[str, Any]) -> tuple[int, int]:
        path: Path = rec["path"]
        ext = path.suffix.lower()
        exists_rank = 0 if path.is_file() else 1
        ext_rank = 0 if ext == ".png" else (1 if ext == ".dds" else 2)
        return (exists_rank, ext_rank)

    ordered = sorted(candidates, key=rank)
    for rec in ordered:
        p: Path = rec["path"]
        if not require_exists or p.is_file():
            return p
    return None


def _is_stub_size(width: Any, height: Any) -> bool:
    return (
        isinstance(width, int)
        and isinstance(height, int)
        and width > 0
        and height > 0
        and width <= 8
        and height <= 8
    )


def resolve_material_textures(
    material_name: str,
    extras: dict[str, Any] | None,
    gltf_mat: dict[str, Any] | None,
    manifest_idx: dict[str, Any] | None,
    glb_dir: Path | None,
    *,
    require_exists: bool = True,
) -> dict[str, Path]:
    """Resolve raw texture file paths for a material from manifest + GLB extras.

    Returns a mapping from canonical slot name (`diffusetex`, `speculartex`,
    `speculartex2`, `bumptex`, `muv_pbr_spec`, `emissivetex`) to `Path`.
    """
    ex = extras or {}
    part, idx, h8 = parse_material_key(material_name)
    if h8 is None:
        eh = ex.get("shader_name_hash")
        if isinstance(eh, str) and len(eh.strip()) == 8:
            h8 = eh.strip().lower()

    resolved: dict[str, Path] = {}

    # 1. Exact `(part, shader_index, shader_hash8)` match in `raw_textures/manifest.json`.
    if manifest_idx is not None:
        by_pm = manifest_idx["by_part_mat"]
        slot_map = by_pm.get((part, idx, h8))
        if slot_map is None and part is None:
            # Standalone model exports may store part=model_name in manifest while GLB uses shaderNN_hash.
            for (mpart, midx, mh8), smap in by_pm.items():
                if midx == idx and mh8 == h8:
                    slot_map = smap
                    break
        if slot_map:
            for slot, recs in slot_map.items():
                valid = [
                    r
                    for r in recs
                    if r["hash"] not in PLACEHOLDER_HASHES
                    and not _is_stub_size(r.get("width"), r.get("height"))
                ]
                chosen = _pick_best_file(valid, require_exists=require_exists)
                if chosen is not None:
                    resolved[slot] = chosen

    # 2. Fill missing slots using GLB `extras["textures"]` via manifest hash or GLB-relative path.
    tex_list = ex.get("textures")
    if isinstance(tex_list, list):
        for t in tex_list:
            if not isinstance(t, dict):
                continue
            ph = str(t.get("param_hash") or "").strip().lower()
            slot = normalize_slot_name(t.get("param_name")) or PARAM_HASH_TO_SLOT.get(ph)
            if slot is None or slot in resolved:
                continue
            h64 = str(t.get("hash64") or "").strip().lower()
            if h64 in PLACEHOLDER_HASHES:
                continue
            if _is_stub_size(t.get("width"), t.get("height")):
                continue

            # 2a. Try raw_textures manifest by exact texture hash first.
            if manifest_idx is not None and h64:
                recs = manifest_idx["by_hash"].get(h64, [])
                chosen = _pick_best_file(recs, require_exists=require_exists)
                if chosen is not None:
                    resolved[slot] = chosen
                    continue

            # 2b. Fallback to relative `png` or `dds` path in `extras["textures"]`.
            if glb_dir is not None:
                for key in ("png", "dds"):
                    rel = t.get(key)
                    if isinstance(rel, str) and rel:
                        cand = (glb_dir / rel).resolve()
                        if not require_exists or cand.is_file():
                            resolved[slot] = cand
                            break

    # 3. Discover `Asset.Material` (`muv_pbr_spec`) raw file from GLB `*_muv_mr.png` URI if not yet found.
    if "muv_pbr_spec" not in resolved and isinstance(gltf_mat, dict):
        mr_uri = _extract_gltf_mr_uri(gltf_mat)
        if mr_uri:
            m = _MUV_MR_URI_RE.search(mr_uri)
            if m:
                spec_h = m.group(1).lower()
                if manifest_idx is not None:
                    recs = manifest_idx["by_hash"].get(spec_h, [])
                    chosen = _pick_best_file(recs, require_exists=require_exists)
                    if chosen is not None:
                        resolved["muv_pbr_spec"] = chosen
                if "muv_pbr_spec" not in resolved:
                    probe_paths: list[Path] = []
                    if manifest_idx is not None:
                        raw_base = manifest_idx["raw_dir"] / "base"
                        probe_paths.append(raw_base / f"{spec_h}.png")
                        probe_paths.append(raw_base / f"{spec_h}.dds")
                    if glb_dir is not None:
                        mr_parent = (glb_dir / mr_uri).resolve().parent
                        probe_paths.append(mr_parent / f"{spec_h}.png")
                        probe_paths.append(mr_parent / f"{spec_h}.dds")
                    for cand in probe_paths:
                        if cand.is_file():
                            resolved["muv_pbr_spec"] = cand
                            break

    return resolved


def _extract_gltf_mr_uri(gltf_mat: dict[str, Any]) -> str | None:
    """Extract `metallicRoughnessTexture` URI if stored inline or pre-resolved."""
    pbr = gltf_mat.get("pbrMetallicRoughness")
    if not isinstance(pbr, dict):
        return None
    mr = pbr.get("metallicRoughnessTexture")
    if isinstance(mr, dict):
        uri = mr.get("uri") or mr.get("_uri")
        if isinstance(uri, str) and uri:
            return uri
    return None


def extract_glb_material_table(doc: dict[str, Any]) -> dict[str, dict[str, Any]]:
    """Map material names from a GLB JSON document to `{extras, gltf_mat}` records."""
    images = doc.get("images", [])
    textures = doc.get("textures", [])

    def resolve_tex_uri(tex_ref: Any) -> str | None:
        if not isinstance(tex_ref, dict):
            return None
        idx = tex_ref.get("index")
        if isinstance(idx, int) and 0 <= idx < len(textures):
            src = textures[idx].get("source")
            if isinstance(src, int) and 0 <= src < len(images):
                uri = images[src].get("uri")
                if isinstance(uri, str) and uri:
                    return uri
        return None

    table: dict[str, dict[str, Any]] = {}
    for mat in doc.get("materials", []):
        if not isinstance(mat, dict):
            continue
        name = mat.get("name")
        if not isinstance(name, str) or not name:
            continue
        mat_copy = dict(mat)
        pbr = mat_copy.get("pbrMetallicRoughness")
        if isinstance(pbr, dict):
            pbr_copy = dict(pbr)
            mr = pbr_copy.get("metallicRoughnessTexture")
            if isinstance(mr, dict):
                mr_uri = resolve_tex_uri(mr)
                if mr_uri:
                    mr_copy = dict(mr)
                    mr_copy["_uri"] = mr_uri
                    pbr_copy["metallicRoughnessTexture"] = mr_copy
            mat_copy["pbrMetallicRoughness"] = pbr_copy
        table[name] = {
            "extras": mat.get("extras") if isinstance(mat.get("extras"), dict) else {},
            "gltf_mat": mat_copy,
        }
    return table


def extract_skin_params(extras: dict[str, Any] | None) -> dict[str, Any]:
    """Extract numeric skin parameters (`f0`, `occlusion_strength`, `translucency_bias`, `sss_radius`)."""
    ex = extras or {}
    ss = ex.get("skin_spec") if isinstance(ex.get("skin_spec"), dict) else {}
    f0 = ss.get("f0")
    if not isinstance(f0, (int, float)):
        fresnel = ss.get("fresnel")
        f0 = 0.04 * (1.0 + float(fresnel)) if isinstance(fresnel, (int, float)) else 0.04

    occ_strength = 0.0
    occ = ss.get("occlusion")
    if isinstance(occ, dict) and isinstance(occ.get("strength"), (int, float)):
        occ_strength = float(occ["strength"])

    trans_bias = 0.0
    sss_radius = (1.0, 0.2, 0.1)
    tr = ss.get("translucency")
    if isinstance(tr, dict):
        if isinstance(tr.get("bias"), (int, float)):
            trans_bias = float(tr["bias"])
        prof = tr.get("profile")
        if isinstance(prof, dict):
            radii = prof.get("radii_mm")
            if isinstance(radii, list) and len(radii) == 3 and all(isinstance(v, (int, float)) for v in radii):
                r_max = max(float(radii[0]), 1e-4)
                sss_radius = (
                    max(float(radii[0]) / r_max, 0.02),
                    max(float(radii[1]) / r_max, 0.02),
                    max(float(radii[2]) / r_max, 0.02),
                )

    return {
        "f0": max(0.0, min(float(f0), 0.16)),
        "occlusion_strength": max(0.0, min(occ_strength, 1.0)),
        "translucency_bias": max(0.0, min(trans_bias, 1.0)),
        "sss_radius": sss_radius,
    }


def extract_muv_is_cutout_or_alpha(
    shader_name: str | None,
    shader_hash: str | None,
    gltf_mat: dict[str, Any] | None,
) -> bool:
    """True when an MUV or standard material uses alpha cutout or alpha blend."""
    h = (shader_hash or "").strip().lower()
    sn = (shader_name or "").strip().lower()
    if h in MUV_CUTOUT_OR_ALPHA_HASHES or "cutout" in sn or "_alpha" in sn:
        return True
    if isinstance(gltf_mat, dict):
        mode = str(gltf_mat.get("alphaMode", "OPAQUE")).upper()
        if mode in ("MASK", "BLEND"):
            return True
    return False


# ---------------------------------------------------------------------------
# Blender Shader Node Group Builders (Blender 4.0–5.x)
# ---------------------------------------------------------------------------


def _add_socket(
    ng: Any,
    name: str,
    in_out: str,
    socket_type: str,
    default: Any = None,
    min_value: float | None = None,
    max_value: float | None = None,
) -> Any:
    sock = ng.interface.new_socket(name=name, in_out=in_out, socket_type=socket_type)
    if default is not None and hasattr(sock, "default_value"):
        sock.default_value = default
    if min_value is not None and hasattr(sock, "min_value"):
        sock.min_value = min_value
    if max_value is not None and hasattr(sock, "max_value"):
        sock.max_value = max_value
    return sock


def _wire_directx_normal(
    nt: Any,
    normal_color_out: Any,
    flip_out: Any,
    strength_out: Any,
    x: float,
    y: float,
) -> Any:
    """Flip DirectX normal green channel (`1 - G`) when `flip_out == 1` and feed Normal Map."""
    sep = nt.nodes.new("ShaderNodeSeparateColor")
    sep.location = (x, y)
    nt.links.new(normal_color_out, sep.inputs["Color"])

    inv_g = nt.nodes.new("ShaderNodeMath")
    inv_g.operation = "SUBTRACT"
    inv_g.inputs[0].default_value = 1.0
    inv_g.location = (x + 180, y - 40)
    nt.links.new(sep.outputs["Green"], inv_g.inputs[1])

    mix_g = nt.nodes.new("ShaderNodeMix")
    mix_g.data_type = "FLOAT"
    mix_g.location = (x + 360, y - 20)
    nt.links.new(flip_out, mix_g.inputs[0])
    nt.links.new(sep.outputs["Green"], mix_g.inputs[2])
    nt.links.new(inv_g.outputs["Value"], mix_g.inputs[3])

    comb = nt.nodes.new("ShaderNodeCombineColor")
    comb.location = (x + 540, y)
    nt.links.new(sep.outputs["Red"], comb.inputs["Red"])
    nt.links.new(mix_g.outputs[0], comb.inputs["Green"])
    nt.links.new(sep.outputs["Blue"], comb.inputs["Blue"])

    nmap = nt.nodes.new("ShaderNodeNormalMap")
    nmap.space = "TANGENT"
    nmap.location = (x + 720, y)
    nt.links.new(strength_out, nmap.inputs["Strength"])
    nt.links.new(comb.outputs["Color"], nmap.inputs["Color"])
    return nmap.outputs["Normal"]


def _set_bsdf_input(bsdf: Any, name: str, value: Any) -> None:
    if name in bsdf.inputs:
        bsdf.inputs[name].default_value = value


def _link_bsdf(nt: Any, out_sock: Any, bsdf: Any, name: str) -> None:
    if name in bsdf.inputs:
        nt.links.new(out_sock, bsdf.inputs[name])


def ensure_group_standard_pbr() -> Any:
    """Create (or return existing) `SixNG_Raw_StandardPBR` reusable shader node group."""
    existing = bpy.data.node_groups.get(GROUP_STANDARD_PBR)
    if existing is not None:
        return existing

    ng = bpy.data.node_groups.new(GROUP_STANDARD_PBR, "ShaderNodeTree")
    _add_socket(ng, "BSDF", "OUTPUT", "NodeSocketShader")

    _add_socket(ng, "Base Color", "INPUT", "NodeSocketColor", (0.8, 0.8, 0.8, 1.0))
    _add_socket(ng, "Specular Map", "INPUT", "NodeSocketColor", (0.0, 0.65, 1.0, 1.0))
    _add_socket(ng, "Has Specular Map", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Default Metallic", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Default Roughness", "INPUT", "NodeSocketFloat", 0.65, 0.0, 1.0)
    _add_socket(ng, "Normal Map", "INPUT", "NodeSocketColor", (0.5, 0.5, 1.0, 1.0))
    _add_socket(ng, "Normal Strength", "INPUT", "NodeSocketFloat", 1.0, 0.0, 4.0)
    _add_socket(ng, "DirectX Normal Flip", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)
    _add_socket(ng, "Emission Color", "INPUT", "NodeSocketColor", (0.0, 0.0, 0.0, 1.0))
    _add_socket(ng, "Emission Strength", "INPUT", "NodeSocketFloat", 0.0, 0.0, 100.0)
    _add_socket(ng, "Alpha", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)

    gi = ng.nodes.new("NodeGroupInput")
    gi.location = (-900, 0)
    go = ng.nodes.new("NodeGroupOutput")
    go.location = (650, 0)

    sep_spec = ng.nodes.new("ShaderNodeSeparateColor")
    sep_spec.location = (-560, 180)
    ng.links.new(gi.outputs["Specular Map"], sep_spec.inputs["Color"])

    mix_metal = ng.nodes.new("ShaderNodeMix")
    mix_metal.data_type = "FLOAT"
    mix_metal.location = (-280, 240)
    ng.links.new(gi.outputs["Has Specular Map"], mix_metal.inputs[0])
    ng.links.new(gi.outputs["Default Metallic"], mix_metal.inputs[2])
    ng.links.new(sep_spec.outputs["Red"], mix_metal.inputs[3])

    mix_rough = ng.nodes.new("ShaderNodeMix")
    mix_rough.data_type = "FLOAT"
    mix_rough.location = (-280, 60)
    ng.links.new(gi.outputs["Has Specular Map"], mix_rough.inputs[0])
    ng.links.new(gi.outputs["Default Roughness"], mix_rough.inputs[2])
    ng.links.new(sep_spec.outputs["Green"], mix_rough.inputs[3])

    norm_out = _wire_directx_normal(
        ng,
        gi.outputs["Normal Map"],
        gi.outputs["DirectX Normal Flip"],
        gi.outputs["Normal Strength"],
        -560,
        -240,
    )

    bsdf = ng.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.location = (320, 40)
    _link_bsdf(ng, gi.outputs["Base Color"], bsdf, "Base Color")
    _link_bsdf(ng, mix_metal.outputs[0], bsdf, "Metallic")
    _link_bsdf(ng, mix_rough.outputs[0], bsdf, "Roughness")
    _link_bsdf(ng, norm_out, bsdf, "Normal")
    _link_bsdf(ng, gi.outputs["Emission Color"], bsdf, "Emission Color")
    _link_bsdf(ng, gi.outputs["Emission Strength"], bsdf, "Emission Strength")
    _link_bsdf(ng, gi.outputs["Alpha"], bsdf, "Alpha")

    ng.links.new(bsdf.outputs["BSDF"], go.inputs["BSDF"])
    return ng


def ensure_group_muv() -> Any:
    """Create (or return existing) `SixNG_Raw_MUV` reusable shader node group."""
    existing = bpy.data.node_groups.get(GROUP_MUV)
    if existing is not None:
        return existing

    ng = bpy.data.node_groups.new(GROUP_MUV, "ShaderNodeTree")
    _add_socket(ng, "BSDF", "OUTPUT", "NodeSocketShader")

    _add_socket(ng, "Base Color", "INPUT", "NodeSocketColor", (0.8, 0.8, 0.8, 1.0))
    _add_socket(ng, "Asset Material Map", "INPUT", "NodeSocketColor", (0.0, 0.65, 1.0, 1.0))
    _add_socket(ng, "Use Asset Material", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Specular Map", "INPUT", "NodeSocketColor", (0.0, 0.5, 0.5, 1.0))
    _add_socket(ng, "Has Specular Map", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Specular2 Map", "INPUT", "NodeSocketColor", (0.5, 0.5, 0.5, 1.0))
    _add_socket(ng, "Has Specular2 Map", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Normal Map", "INPUT", "NodeSocketColor", (0.5, 0.5, 1.0, 1.0))
    _add_socket(ng, "Normal Strength", "INPUT", "NodeSocketFloat", 1.0, 0.0, 4.0)
    _add_socket(ng, "DirectX Normal Flip", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)
    _add_socket(ng, "Base Metallic", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Base Roughness", "INPUT", "NodeSocketFloat", 0.7, 0.0, 1.0)
    _add_socket(ng, "Curvature Strength", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Roughness Overlay Strength", "INPUT", "NodeSocketFloat", 0.4, 0.0, 1.0)
    _add_socket(ng, "Alpha", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)

    gi = ng.nodes.new("NodeGroupInput")
    gi.location = (-1200, 0)
    go = ng.nodes.new("NodeGroupOutput")
    go.location = (820, 0)

    # Branch A: Asset.Material (`muv_pbr_spec`: R = Metallic, G = Roughness)
    sep_am = ng.nodes.new("ShaderNodeSeparateColor")
    sep_am.location = (-860, 420)
    ng.links.new(gi.outputs["Asset Material Map"], sep_am.inputs["Color"])

    # Branch B: Curvature/wear `speculartex` (G Overlay + B Linear Light) + `speculartex2.G` roughness
    sep_sp = ng.nodes.new("ShaderNodeSeparateColor")
    sep_sp.location = (-860, 160)
    ng.links.new(gi.outputs["Specular Map"], sep_sp.inputs["Color"])

    sep_sp2 = ng.nodes.new("ShaderNodeSeparateColor")
    sep_sp2.location = (-860, -80)
    ng.links.new(gi.outputs["Specular2 Map"], sep_sp2.inputs["Color"])

    # Curvature factor = Curvature Strength * Has Specular Map
    curv_fac = ng.nodes.new("ShaderNodeMath")
    curv_fac.operation = "MULTIPLY"
    curv_fac.location = (-600, 240)
    ng.links.new(gi.outputs["Curvature Strength"], curv_fac.inputs[0])
    ng.links.new(gi.outputs["Has Specular Map"], curv_fac.inputs[1])

    # Overlay Spec.G onto Base Color
    curv_ov = ng.nodes.new("ShaderNodeMix")
    curv_ov.data_type = "RGBA"
    curv_ov.blend_type = "OVERLAY"
    curv_ov.clamp_result = True
    curv_ov.location = (-360, 320)
    ng.links.new(curv_fac.outputs["Value"], curv_ov.inputs[0])
    ng.links.new(gi.outputs["Base Color"], curv_ov.inputs[6])
    ng.links.new(sep_sp.outputs["Green"], curv_ov.inputs[7])

    # Linear Light Spec.B (half strength) onto curvature-shaded base
    ll_fac = ng.nodes.new("ShaderNodeMath")
    ll_fac.operation = "MULTIPLY"
    ll_fac.inputs[1].default_value = 0.5
    ll_fac.location = (-360, 140)
    ng.links.new(curv_fac.outputs["Value"], ll_fac.inputs[0])

    curv_ll = ng.nodes.new("ShaderNodeMix")
    curv_ll.data_type = "RGBA"
    curv_ll.blend_type = "LINEAR_LIGHT"
    curv_ll.clamp_result = True
    curv_ll.location = (-120, 320)
    ng.links.new(ll_fac.outputs["Value"], curv_ll.inputs[0])
    ng.links.new(curv_ov.outputs[2], curv_ll.inputs[6])
    ng.links.new(sep_sp.outputs["Blue"], curv_ll.inputs[7])

    # Select final Base Color: Asset.Material skips synthetic curvature overlay
    final_col = ng.nodes.new("ShaderNodeMix")
    final_col.data_type = "RGBA"
    final_col.location = (140, 340)
    ng.links.new(gi.outputs["Use Asset Material"], final_col.inputs[0])
    ng.links.new(curv_ll.outputs[2], final_col.inputs[6])
    ng.links.new(gi.outputs["Base Color"], final_col.inputs[7])

    # Branch B Roughness: Base Roughness + (Spec2.G - 0.5) * Roughness Overlay Strength * Has Specular2 Map
    sp2_delta = ng.nodes.new("ShaderNodeMath")
    sp2_delta.operation = "SUBTRACT"
    sp2_delta.inputs[1].default_value = 0.5
    sp2_delta.location = (-600, -60)
    ng.links.new(sep_sp2.outputs["Green"], sp2_delta.inputs[0])

    sp2_scale = ng.nodes.new("ShaderNodeMath")
    sp2_scale.operation = "MULTIPLY"
    sp2_scale.location = (-400, -100)
    ng.links.new(gi.outputs["Roughness Overlay Strength"], sp2_scale.inputs[0])
    ng.links.new(gi.outputs["Has Specular2 Map"], sp2_scale.inputs[1])

    sp2_term = ng.nodes.new("ShaderNodeMath")
    sp2_term.operation = "MULTIPLY"
    sp2_term.location = (-200, -60)
    ng.links.new(sp2_delta.outputs["Value"], sp2_term.inputs[0])
    ng.links.new(sp2_scale.outputs["Value"], sp2_term.inputs[1])

    muv_rough = ng.nodes.new("ShaderNodeMath")
    muv_rough.operation = "ADD"
    muv_rough.use_clamp = True
    muv_rough.location = (0, -60)
    ng.links.new(gi.outputs["Base Roughness"], muv_rough.inputs[0])
    ng.links.new(sp2_term.outputs["Value"], muv_rough.inputs[1])

    # Select final Metallic & Roughness between Branch B and Branch A (Asset.Material)
    final_metal = ng.nodes.new("ShaderNodeMix")
    final_metal.data_type = "FLOAT"
    final_metal.location = (200, 120)
    ng.links.new(gi.outputs["Use Asset Material"], final_metal.inputs[0])
    ng.links.new(gi.outputs["Base Metallic"], final_metal.inputs[2])
    ng.links.new(sep_am.outputs["Red"], final_metal.inputs[3])

    final_rough = ng.nodes.new("ShaderNodeMix")
    final_rough.data_type = "FLOAT"
    final_rough.location = (200, -60)
    ng.links.new(gi.outputs["Use Asset Material"], final_rough.inputs[0])
    ng.links.new(muv_rough.outputs["Value"], final_rough.inputs[2])
    ng.links.new(sep_am.outputs["Green"], final_rough.inputs[3])

    norm_out = _wire_directx_normal(
        ng,
        gi.outputs["Normal Map"],
        gi.outputs["DirectX Normal Flip"],
        gi.outputs["Normal Strength"],
        -760,
        -340,
    )

    bsdf = ng.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.location = (480, 40)
    _link_bsdf(ng, final_col.outputs[2], bsdf, "Base Color")
    _link_bsdf(ng, final_metal.outputs[0], bsdf, "Metallic")
    _link_bsdf(ng, final_rough.outputs[0], bsdf, "Roughness")
    _link_bsdf(ng, norm_out, bsdf, "Normal")
    _link_bsdf(ng, gi.outputs["Alpha"], bsdf, "Alpha")

    ng.links.new(bsdf.outputs["BSDF"], go.inputs["BSDF"])
    return ng


def ensure_group_ped_skin() -> Any:
    """Create (or return existing) `SixNG_Raw_PedSkin` reusable shader node group."""
    existing = bpy.data.node_groups.get(GROUP_PED_SKIN)
    if existing is not None:
        return existing

    ng = bpy.data.node_groups.new(GROUP_PED_SKIN, "ShaderNodeTree")
    _add_socket(ng, "BSDF", "OUTPUT", "NodeSocketShader")

    _add_socket(ng, "Base Color", "INPUT", "NodeSocketColor", (0.75, 0.55, 0.45, 1.0))
    _add_socket(ng, "Specular Map", "INPUT", "NodeSocketColor", (0.0, 0.55, 1.0, 1.0))
    _add_socket(ng, "Has Specular Map", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Specular2 Map", "INPUT", "NodeSocketColor", (0.0, 0.0, 0.0, 1.0))
    _add_socket(ng, "Normal Map", "INPUT", "NodeSocketColor", (0.5, 0.5, 1.0, 1.0))
    _add_socket(ng, "Normal Strength", "INPUT", "NodeSocketFloat", 1.0, 0.0, 4.0)
    _add_socket(ng, "DirectX Normal Flip", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)
    _add_socket(ng, "Specular F0", "INPUT", "NodeSocketFloat", 0.04, 0.0, 0.16)
    _add_socket(ng, "Occlusion Strength", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Translucency Bias", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "SSS Weight", "INPUT", "NodeSocketFloat", 0.35, 0.0, 1.0)
    _add_socket(ng, "SSS Scale", "INPUT", "NodeSocketFloat", 0.005, 0.0, 0.1)
    _add_socket(ng, "SSS Radius", "INPUT", "NodeSocketVector", (1.0, 0.2, 0.1))
    _add_socket(ng, "Alpha", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)

    gi = ng.nodes.new("NodeGroupInput")
    gi.location = (-1040, 0)
    go = ng.nodes.new("NodeGroupOutput")
    go.location = (740, 0)

    sep_sp = ng.nodes.new("ShaderNodeSeparateColor")
    sep_sp.location = (-720, 220)
    ng.links.new(gi.outputs["Specular Map"], sep_sp.inputs["Color"])

    # AO = lerp(1.0, Spec.B, Occlusion Strength * Has Specular Map)
    ao_eff = ng.nodes.new("ShaderNodeMath")
    ao_eff.operation = "MULTIPLY"
    ao_eff.location = (-460, 420)
    ng.links.new(gi.outputs["Occlusion Strength"], ao_eff.inputs[0])
    ng.links.new(gi.outputs["Has Specular Map"], ao_eff.inputs[1])

    ao_mix = ng.nodes.new("ShaderNodeMix")
    ao_mix.data_type = "FLOAT"
    ao_mix.inputs[2].default_value = 1.0
    ao_mix.location = (-260, 420)
    ng.links.new(ao_eff.outputs["Value"], ao_mix.inputs[0])
    ng.links.new(sep_sp.outputs["Blue"], ao_mix.inputs[3])

    col_ao = ng.nodes.new("ShaderNodeMix")
    col_ao.data_type = "RGBA"
    col_ao.blend_type = "MULTIPLY"
    col_ao.inputs[0].default_value = 1.0
    col_ao.location = (0, 380)
    ng.links.new(gi.outputs["Base Color"], col_ao.inputs[6])
    ng.links.new(ao_mix.outputs[0], col_ao.inputs[7])

    # Roughness from Spec.G (fallback 0.55 when no spec map)
    rough_mix = ng.nodes.new("ShaderNodeMix")
    rough_mix.data_type = "FLOAT"
    rough_mix.inputs[2].default_value = 0.55
    rough_mix.location = (-260, 220)
    ng.links.new(gi.outputs["Has Specular Map"], rough_mix.inputs[0])
    ng.links.new(sep_sp.outputs["Green"], rough_mix.inputs[3])

    # Subsurface Weight = clamp(Spec.R - Translucency Bias, 0, 1) * SSS Weight * Has Specular Map
    sss_sub = ng.nodes.new("ShaderNodeMath")
    sss_sub.operation = "SUBTRACT"
    sss_sub.use_clamp = True
    sss_sub.location = (-460, 60)
    ng.links.new(sep_sp.outputs["Red"], sss_sub.inputs[0])
    ng.links.new(gi.outputs["Translucency Bias"], sss_sub.inputs[1])

    sss_mul = ng.nodes.new("ShaderNodeMath")
    sss_mul.operation = "MULTIPLY"
    sss_mul.use_clamp = True
    sss_mul.location = (-260, 60)
    ng.links.new(sss_sub.outputs["Value"], sss_mul.inputs[0])
    ng.links.new(gi.outputs["SSS Weight"], sss_mul.inputs[1])

    sss_gate = ng.nodes.new("ShaderNodeMath")
    sss_gate.operation = "MULTIPLY"
    sss_gate.use_clamp = True
    sss_gate.location = (-60, 60)
    ng.links.new(sss_mul.outputs["Value"], sss_gate.inputs[0])
    ng.links.new(gi.outputs["Has Specular Map"], sss_gate.inputs[1])

    # Specular IOR Level = clamp(F0 / 0.08, 0, 1) (exact Principled BSDF dielectric F0)
    spec_lvl = ng.nodes.new("ShaderNodeMath")
    spec_lvl.operation = "DIVIDE"
    spec_lvl.use_clamp = True
    spec_lvl.inputs[1].default_value = 0.08
    spec_lvl.location = (-260, -100)
    ng.links.new(gi.outputs["Specular F0"], spec_lvl.inputs[0])

    norm_out = _wire_directx_normal(
        ng,
        gi.outputs["Normal Map"],
        gi.outputs["DirectX Normal Flip"],
        gi.outputs["Normal Strength"],
        -720,
        -300,
    )

    bsdf = ng.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.location = (380, 60)
    _set_bsdf_input(bsdf, "Metallic", 0.0)
    _link_bsdf(ng, col_ao.outputs[2], bsdf, "Base Color")
    _link_bsdf(ng, rough_mix.outputs[0], bsdf, "Roughness")
    _link_bsdf(ng, spec_lvl.outputs["Value"], bsdf, "Specular IOR Level")
    _link_bsdf(ng, sss_gate.outputs["Value"], bsdf, "Subsurface Weight")
    _link_bsdf(ng, gi.outputs["SSS Scale"], bsdf, "Subsurface Scale")
    _link_bsdf(ng, gi.outputs["SSS Radius"], bsdf, "Subsurface Radius")
    _link_bsdf(ng, norm_out, bsdf, "Normal")
    _link_bsdf(ng, gi.outputs["Alpha"], bsdf, "Alpha")

    ng.links.new(bsdf.outputs["BSDF"], go.inputs["BSDF"])
    return ng


def ensure_group_ped_eye() -> Any:
    """Create (or return existing) `SixNG_Raw_PedEye` reusable shader node group."""
    existing = bpy.data.node_groups.get(GROUP_PED_EYE)
    if existing is not None:
        return existing

    ng = bpy.data.node_groups.new(GROUP_PED_EYE, "ShaderNodeTree")
    _add_socket(ng, "BSDF", "OUTPUT", "NodeSocketShader")

    _add_socket(ng, "Base Color", "INPUT", "NodeSocketColor", (0.8, 0.8, 0.8, 1.0))
    _add_socket(ng, "Specular Map", "INPUT", "NodeSocketColor", (0.0, 0.06, 0.0, 1.0))
    _add_socket(ng, "Has Specular Map", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Is Eye Cap", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Cornea IOR", "INPUT", "NodeSocketFloat", 1.376, 1.0, 2.5)
    _add_socket(ng, "Normal Map", "INPUT", "NodeSocketColor", (0.5, 0.5, 1.0, 1.0))
    _add_socket(ng, "Normal Strength", "INPUT", "NodeSocketFloat", 1.0, 0.0, 4.0)
    _add_socket(ng, "DirectX Normal Flip", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)
    _add_socket(ng, "Alpha", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)

    gi = ng.nodes.new("NodeGroupInput")
    gi.location = (-920, 0)
    go = ng.nodes.new("NodeGroupOutput")
    go.location = (660, 0)

    sep_sp = ng.nodes.new("ShaderNodeSeparateColor")
    sep_sp.location = (-600, 180)
    ng.links.new(gi.outputs["Specular Map"], sep_sp.inputs["Color"])

    # Metallic: 0.0 on eyes, Spec.R on eye caps when spec map present
    cap_metal_gate = ng.nodes.new("ShaderNodeMath")
    cap_metal_gate.operation = "MULTIPLY"
    cap_metal_gate.location = (-360, 280)
    ng.links.new(gi.outputs["Is Eye Cap"], cap_metal_gate.inputs[0])
    ng.links.new(gi.outputs["Has Specular Map"], cap_metal_gate.inputs[1])

    metal_mix = ng.nodes.new("ShaderNodeMix")
    metal_mix.data_type = "FLOAT"
    metal_mix.inputs[2].default_value = 0.0
    metal_mix.location = (-140, 260)
    ng.links.new(cap_metal_gate.outputs["Value"], metal_mix.inputs[0])
    ng.links.new(sep_sp.outputs["Red"], metal_mix.inputs[3])

    # Roughness: Spec.G (fallback 0.06 glossy cornea when no spec map)
    rough_mix = ng.nodes.new("ShaderNodeMix")
    rough_mix.data_type = "FLOAT"
    rough_mix.inputs[2].default_value = 0.06
    rough_mix.location = (-140, 80)
    ng.links.new(gi.outputs["Has Specular Map"], rough_mix.inputs[0])
    ng.links.new(sep_sp.outputs["Green"], rough_mix.inputs[3])

    norm_out = _wire_directx_normal(
        ng,
        gi.outputs["Normal Map"],
        gi.outputs["DirectX Normal Flip"],
        gi.outputs["Normal Strength"],
        -600,
        -220,
    )

    bsdf = ng.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.location = (320, 40)
    _link_bsdf(ng, gi.outputs["Base Color"], bsdf, "Base Color")
    _link_bsdf(ng, metal_mix.outputs[0], bsdf, "Metallic")
    _link_bsdf(ng, rough_mix.outputs[0], bsdf, "Roughness")
    _link_bsdf(ng, gi.outputs["Cornea IOR"], bsdf, "IOR")
    _link_bsdf(ng, norm_out, bsdf, "Normal")
    _link_bsdf(ng, gi.outputs["Alpha"], bsdf, "Alpha")

    ng.links.new(bsdf.outputs["BSDF"], go.inputs["BSDF"])
    return ng


def ensure_all_groups() -> dict[str, Any]:
    """Create or fetch all 4 reusable SixNG raw shader node groups."""
    return {
        "standard_pbr": ensure_group_standard_pbr(),
        "muv": ensure_group_muv(),
        "ped_skin": ensure_group_ped_skin(),
        "ped_eye": ensure_group_ped_eye(),
    }


# ---------------------------------------------------------------------------
# Material rewiring inside Blender
# ---------------------------------------------------------------------------


def _load_image(path: Path, colorspace: str) -> Any:
    abs_path = str(path.resolve())
    img = bpy.data.images.load(abs_path, check_existing=True)
    try:
        img.colorspace_settings.name = colorspace
    except Exception:
        pass
    return img


def _find_existing_base_color_image(mat: Any) -> Any | None:
    """Capture the existing Base Color `ShaderNodeTexImage` image before rebuilding the tree."""
    if mat.node_tree is None:
        return None
    for node in mat.node_tree.nodes:
        if node.type in ("BSDF_PRINCIPLED", "GROUP"):
            bc = node.inputs.get("Base Color")
            if bc and bc.is_linked:
                src = bc.links[0].from_node
                if src.type == "TEX_IMAGE" and src.image is not None:
                    return src.image
                # Handle MixRGB/AO wrapper created by glTF importer.
                for inp in src.inputs:
                    if inp.is_linked and inp.links[0].from_node.type == "TEX_IMAGE":
                        if inp.links[0].from_node.image is not None:
                            return inp.links[0].from_node.image
    return None


def _read_blender_material_extras(mat: Any) -> dict[str, Any]:
    """Convert Blender custom properties (imported from glTF `extras`) into plain Python dicts."""
    out: dict[str, Any] = {}
    for k in mat.keys():
        if k.startswith("_"):
            continue
        out[k] = _to_plain(mat[k])
    return out


def _to_plain(val: Any) -> Any:
    if hasattr(val, "to_dict"):
        return {k: _to_plain(v) for k, v in val.to_dict().items()}
    if hasattr(val, "to_list"):
        return [_to_plain(v) for v in val.to_list()]
    if isinstance(val, dict):
        return {k: _to_plain(v) for k, v in val.items()}
    if isinstance(val, (list, tuple)):
        return [_to_plain(v) for v in val]
    return val


def _add_tex_node(nt: Any, img: Any, label: str, x: float, y: float) -> Any:
    node = nt.nodes.new("ShaderNodeTexImage")
    node.image = img
    node.label = label
    node.location = (x, y)
    return node


def rewire_material(
    mat: Any,
    extras: dict[str, Any],
    gltf_mat: dict[str, Any] | None,
    manifest_idx: dict[str, Any] | None,
    glb_dir: Path | None,
    groups: dict[str, Any],
    *,
    keep_baked_albedo: bool = False,
    directx_flip: bool = True,
) -> dict[str, Any]:
    """Rewire one Blender material to its SixNG Raw PBR node group."""
    _, _, h8 = parse_material_key(mat.name)
    shader_hash = (extras.get("shader_name_hash") or h8 or "").strip().lower()
    shader_name = extras.get("shader_name")
    family, is_eye_cap = classify_shader_family(shader_name, shader_hash, extras)

    resolved = resolve_material_textures(
        mat.name, extras, gltf_mat, manifest_idx, glb_dir, require_exists=True
    )

    existing_bc_img = _find_existing_base_color_image(mat)
    if mat.node_tree is None:
        mat.use_nodes = True
    nt = mat.node_tree
    nt.nodes.clear()

    out_node = nt.nodes.new("ShaderNodeOutputMaterial")
    out_node.location = (460, 0)

    grp_node = nt.nodes.new("ShaderNodeGroup")
    grp_node.node_tree = groups[family]
    grp_node.label = group_name_for_family(family)
    grp_node.location = (120, 0)
    nt.links.new(grp_node.outputs["BSDF"], out_node.inputs["Surface"])

    # Configure DirectX flip & normal map
    flip_val = 1.0 if directx_flip else 0.0
    if "DirectX Normal Flip" in grp_node.inputs:
        grp_node.inputs["DirectX Normal Flip"].default_value = flip_val

    # Base Color image:
    # - Use raw `diffusetex` when present and `--keep-baked-albedo` is not set.
    # - Otherwise preserve existing GLB Base Color image (essential for procedural MUV fabric presets).
    using_raw_albedo = False
    bc_tex_node = None
    if not keep_baked_albedo and "diffusetex" in resolved:
        bc_img = _load_image(resolved["diffusetex"], "sRGB")
        bc_tex_node = _add_tex_node(nt, bc_img, "Raw diffusetex", -340, 340)
        nt.links.new(bc_tex_node.outputs["Color"], grp_node.inputs["Base Color"])
        using_raw_albedo = True
    elif existing_bc_img is not None:
        bc_tex_node = _add_tex_node(nt, existing_bc_img, "Baked Base Color", -340, 340)
        nt.links.new(bc_tex_node.outputs["Color"], grp_node.inputs["Base Color"])
    elif isinstance(gltf_mat, dict):
        pbr = gltf_mat.get("pbrMetallicRoughness") or {}
        bcf = pbr.get("baseColorFactor")
        if isinstance(bcf, list) and len(bcf) == 4:
            grp_node.inputs["Base Color"].default_value = tuple(float(c) for c in bcf)

    # Normal map (`bumptex`)
    if "bumptex" in resolved:
        n_img = _load_image(resolved["bumptex"], "Non-Color")
        n_node = _add_tex_node(nt, n_img, "Raw bumptex", -340, -340)
        nt.links.new(n_node.outputs["Color"], grp_node.inputs["Normal Map"])
        grp_node.inputs["Normal Strength"].default_value = 1.0
    else:
        grp_node.inputs["Normal Strength"].default_value = 0.0

    # Specular / Material maps per shader family
    spec_node = None
    if "speculartex" in resolved:
        sp_img = _load_image(resolved["speculartex"], "Non-Color")
        spec_node = _add_tex_node(nt, sp_img, "Raw speculartex", -340, 60)
        nt.links.new(spec_node.outputs["Color"], grp_node.inputs["Specular Map"])
        if "Has Specular Map" in grp_node.inputs:
            grp_node.inputs["Has Specular Map"].default_value = 1.0

    if family == "muv":
        if "speculartex2" in resolved:
            sp2_img = _load_image(resolved["speculartex2"], "Non-Color")
            sp2_node = _add_tex_node(nt, sp2_img, "Raw speculartex2", -340, -140)
            nt.links.new(sp2_node.outputs["Color"], grp_node.inputs["Specular2 Map"])
            grp_node.inputs["Has Specular2 Map"].default_value = 1.0
        if "muv_pbr_spec" in resolved:
            am_img = _load_image(resolved["muv_pbr_spec"], "Non-Color")
            am_node = _add_tex_node(nt, am_img, "Raw Asset.Material", -640, 180)
            nt.links.new(am_node.outputs["Color"], grp_node.inputs["Asset Material Map"])
            grp_node.inputs["Use Asset Material"].default_value = 1.0
        else:
            grp_node.inputs["Use Asset Material"].default_value = 0.0
            # Avoid double-applying curvature over an already-baked fabric texture.
            grp_node.inputs["Curvature Strength"].default_value = 1.0 if using_raw_albedo else 0.0

    elif family == "ped_skin":
        if "speculartex2" in resolved:
            sp2_img = _load_image(resolved["speculartex2"], "Non-Color")
            sp2_node = _add_tex_node(nt, sp2_img, "Raw speculartex2", -340, -140)
            nt.links.new(sp2_node.outputs["Color"], grp_node.inputs["Specular2 Map"])
        skin_p = extract_skin_params(extras)
        grp_node.inputs["Specular F0"].default_value = skin_p["f0"]
        grp_node.inputs["Occlusion Strength"].default_value = skin_p["occlusion_strength"]
        grp_node.inputs["Translucency Bias"].default_value = skin_p["translucency_bias"]
        grp_node.inputs["SSS Radius"].default_value = skin_p["sss_radius"]

    elif family == "ped_eye":
        grp_node.inputs["Is Eye Cap"].default_value = 1.0 if is_eye_cap else 0.0
        grp_node.inputs["Cornea IOR"].default_value = 1.376

    elif family == "standard_pbr":
        if "emissivetex" in resolved:
            em_img = _load_image(resolved["emissivetex"], "sRGB")
            em_node = _add_tex_node(nt, em_img, "Raw emissivetex", -640, -140)
            nt.links.new(em_node.outputs["Color"], grp_node.inputs["Emission Color"])
            grp_node.inputs["Emission Strength"].default_value = 1.0

    # Alpha handling for cutout / alpha-blended materials
    is_alpha = extract_muv_is_cutout_or_alpha(shader_name, shader_hash, gltf_mat)
    if is_alpha:
        if family == "muv" and spec_node is not None:
            nt.links.new(spec_node.outputs["Alpha"], grp_node.inputs["Alpha"])
        elif bc_tex_node is not None:
            nt.links.new(bc_tex_node.outputs["Alpha"], grp_node.inputs["Alpha"])

    return {
        "material": mat.name,
        "family": family,
        "group": group_name_for_family(family),
        "is_eye_cap": is_eye_cap,
        "using_raw_albedo": using_raw_albedo,
        "slots": sorted(resolved.keys()),
    }


def discover_raw_dir(explicit: str | None, model_path: Path | None) -> Path | None:
    """Locate `raw_textures/` from `--raw-dir`, `<model_dir>/raw_textures`, or Blender scene paths."""
    if explicit:
        p = Path(explicit).resolve()
        return p if p.is_dir() else None
    if model_path is not None:
        cand = model_path.resolve().parent / "raw_textures"
        if cand.is_dir():
            return cand
    if bpy is not None:
        if bpy.data.filepath:
            cand = Path(bpy.data.filepath).resolve().parent / "raw_textures"
            if cand.is_dir():
                return cand
        for img in bpy.data.images:
            if not img.filepath:
                continue
            try:
                ip = Path(bpy.path.abspath(img.filepath)).resolve()
            except Exception:
                continue
            for parent in (ip.parent, ip.parent.parent, ip.parent.parent.parent):
                cand = parent / "raw_textures"
                if cand.is_dir():
                    return cand
    return None


def _armature_of_object(obj: Any) -> Any | None:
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


def _collect_target_meshes(scoped_to_selection: bool) -> list[Any]:
    """Return mesh objects to rewire: scoped to active/selected character if selected, else all meshes."""
    all_meshes = [o for o in bpy.data.objects if o.type == "MESH" and o.data is not None]
    if not scoped_to_selection:
        return all_meshes

    selected = list(getattr(bpy.context, "selected_objects", ()))
    active = getattr(bpy.context, "active_object", None)
    if active is not None and active not in selected:
        selected.insert(0, active)
    if not selected:
        return all_meshes

    # If any armature (or child/bound mesh of an armature) is selected, target all meshes of those armatures.
    arms: list[Any] = []
    for obj in selected:
        arm = _armature_of_object(obj)
        if arm is not None and arm not in arms:
            arms.append(arm)
    if arms:
        arm_set = set(arms)
        scoped = [
            o
            for o in all_meshes
            if o.parent in arm_set
            or any(m.type == "ARMATURE" and m.object in arm_set for m in o.modifiers)
            or o in selected
        ]
        if scoped:
            return scoped

    # Otherwise scope to directly selected meshes (if any).
    sel_meshes = [o for o in selected if o.type == "MESH" and o.data is not None]
    return sel_meshes if sel_meshes else all_meshes


def process_scene(opts: dict[str, Any]) -> dict[str, Any]:
    """Import optional GLB, build reusable raw PBR groups, and rewire matching materials."""
    if bpy is None:
        raise RuntimeError("process_scene() requires Blender's `bpy` module")

    model_path = Path(opts["model"]).resolve() if opts.get("model") else None
    glb_dir = model_path.parent if model_path is not None else None
    glb_materials: dict[str, dict[str, Any]] = {}

    if model_path is not None:
        if not model_path.is_file():
            raise SystemExit(f"model file not found: {model_path}")
        doc = read_glb_json(model_path)
        glb_materials = extract_glb_material_table(doc)
        # Clear default startup cube/light/camera when importing a fresh GLB from CLI.
        bpy.ops.wm.read_factory_settings(use_empty=True)
        bpy.ops.import_scene.gltf(filepath=str(model_path))

    raw_dir = discover_raw_dir(opts.get("raw_dir"), model_path)
    manifest_idx = None
    if raw_dir is not None and (raw_dir / "manifest.json").is_file():
        manifest_idx = load_manifest(raw_dir / "manifest.json")

    name_filter = re.compile(opts["materials"]) if opts.get("materials") else None
    groups = ensure_all_groups()

    # Collect target materials from target character meshes (preserving deterministic order).
    seen: set[str] = set()
    target_mats: list[Any] = []
    for obj in _collect_target_meshes(scoped_to_selection=(model_path is None)):
        for mat in obj.data.materials:
            if mat is None or mat.name in seen:
                continue
            if name_filter is not None and not name_filter.search(mat.name):
                continue
            seen.add(mat.name)
            target_mats.append(mat)

    report_items: list[dict[str, Any]] = []
    family_counts: dict[str, int] = {}

    for mat in target_mats:
        base_name = strip_blender_dup_suffix(mat.name)
        glb_rec = glb_materials.get(mat.name) or glb_materials.get(base_name)
        if glb_rec is not None:
            extras = glb_rec["extras"]
            gltf_mat = glb_rec["gltf_mat"]
        else:
            extras = _read_blender_material_extras(mat)
            gltf_mat = None

        res = rewire_material(
            mat,
            extras,
            gltf_mat,
            manifest_idx,
            glb_dir,
            groups,
            keep_baked_albedo=bool(opts.get("keep_baked_albedo")),
            directx_flip=bool(opts.get("directx_flip", True)),
        )
        report_items.append(res)
        fam = res["family"]
        family_counts[fam] = family_counts.get(fam, 0) + 1

    if opts.get("save"):
        save_path = Path(opts["save"]).resolve()
        save_path.parent.mkdir(parents=True, exist_ok=True)
        bpy.ops.wm.save_as_mainfile(filepath=str(save_path))

    if opts.get("export_glb"):
        out_glb = Path(opts["export_glb"]).resolve()
        out_glb.parent.mkdir(parents=True, exist_ok=True)
        bpy.ops.export_scene.gltf(filepath=str(out_glb), export_format="GLB")

    return {
        "model": str(model_path) if model_path else None,
        "raw_dir": str(raw_dir) if raw_dir else None,
        "manifest_loaded": manifest_idx is not None,
        "groups": sorted(g.name for g in groups.values()),
        "materials_rewired": len(report_items),
        "family_counts": family_counts,
        "items": report_items,
    }


def _script_argv() -> list[str]:
    if "--" in sys.argv:
        return sys.argv[sys.argv.index("--") + 1 :]
    return list(ARGS)


def main(argv: list[str] | None = None) -> int:
    opts = parse_args(_script_argv() if argv is None else argv)
    summary = process_scene(opts)
    print(json.dumps(summary, indent=2))
    return 0


_REGISTERED_CLASSES: tuple = ()


def _define_ui_classes():
    from bpy.props import BoolProperty, StringProperty
    from bpy.types import Operator, Panel, PropertyGroup

    class SIXNGRawMatSettings(PropertyGroup):
        __annotations__ = {
            "raw_dir": StringProperty(
                name="Raw Textures Folder",
                default="",
                subtype="DIR_PATH",
                description="Optional path to raw_textures/ (blank = auto-detect from loaded textures or .blend folder)",
            ),
            "keep_baked_albedo": BoolProperty(
                name="Keep Baked Albedo",
                default=False,
                description="Keep the GLB's baked Base Color while wiring raw spec/normal/SSS/AO/MUV node groups",
            ),
            "directx_flip": BoolProperty(
                name="DirectX Normal Flip (1 - G)",
                default=True,
                description="Flip normal map green channel from DirectX to OpenGL tangent space",
            ),
        }

    class SIXNG_OT_apply_raw_materials(Operator):
        bl_idname = "sixng.apply_raw_materials"
        bl_label = "Apply Raw PBR Materials"
        bl_description = "Wire untouched SixNG --raw-textures into reusable Raw PBR shader node groups on the selected character"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context):
            p = context.scene.sixng_rawmat_settings
            opts = {
                "model": None,
                "raw_dir": bpy.path.abspath(p.raw_dir) if p.raw_dir.strip() else None,
                "keep_baked_albedo": p.keep_baked_albedo,
                "directx_flip": p.directx_flip,
                "materials": None,
                "save": None,
                "export_glb": None,
            }
            try:
                summary = process_scene(opts)
            except Exception as exc:
                self.report({"ERROR"}, str(exc))
                return {"CANCELLED"}
            self.report(
                {"INFO"},
                f"Rewired {summary['materials_rewired']} materials ({summary['family_counts']})",
            )
            return {"FINISHED"}

    class SIXNG_PT_raw_materials(Panel):
        bl_label = "Raw PBR Materials"
        bl_idname = "SIXNG_PT_raw_materials"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "SixNG"

        def draw(self, context):
            layout = self.layout
            p = context.scene.sixng_rawmat_settings
            layout.prop(p, "raw_dir")
            layout.prop(p, "keep_baked_albedo")
            layout.prop(p, "directx_flip")
            layout.separator()
            layout.operator("sixng.apply_raw_materials", icon="NODE_MATERIAL")

    return (SIXNGRawMatSettings, SIXNG_OT_apply_raw_materials, SIXNG_PT_raw_materials)


def register() -> None:
    global _REGISTERED_CLASSES
    from bpy.props import PointerProperty

    unregister()
    classes = _define_ui_classes()
    for cls in classes:
        bpy.utils.register_class(cls)
    bpy.types.Scene.sixng_rawmat_settings = PointerProperty(type=classes[0])
    _REGISTERED_CLASSES = classes


def unregister() -> None:
    global _REGISTERED_CLASSES
    if hasattr(bpy.types.Scene, "sixng_rawmat_settings"):
        del bpy.types.Scene.sixng_rawmat_settings
    for cls in reversed(_REGISTERED_CLASSES):
        try:
            bpy.utils.unregister_class(cls)
        except Exception:
            pass
    _REGISTERED_CLASSES = ()


if __name__ == "__main__":
    if "--" in sys.argv:
        raise SystemExit(main())
    if bpy is not None and not bpy.app.background:
        register()
    raise SystemExit(main())
