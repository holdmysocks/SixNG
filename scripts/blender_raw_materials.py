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
import math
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
GROUP_GRADIENT3 = "SixNG_Raw_Gradient3"
GROUP_STITCH_OVERLAY = "SixNG_Raw_StitchOverlay"
GROUP_DECAL_OVERLAY = "SixNG_Raw_DecalOverlay"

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
        "39ddb9ca",  # ped_standard_muv_secmo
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
    "8adb8480": "materialid",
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
        if low in ("materialid", "materialidtex"):
            return "materialid"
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

    by_recipe: dict[tuple[str | None, int | None, str | None], dict[str, Any]] = {}
    for mat_rec in data.get("materials", []):
        if not isinstance(mat_rec, dict):
            continue
        part = mat_rec.get("part")
        part_norm = part.strip().lower() if isinstance(part, str) and part.strip() else None
        mat_raw = mat_rec.get("material")
        _, idx, h8 = parse_material_key(mat_raw) if isinstance(mat_raw, str) else (None, None, None)
        if h8 is None and isinstance(mat_rec.get("shader_hash"), str):
            h8 = mat_rec["shader_hash"].strip().lower()
        by_recipe[(part_norm, idx, h8)] = mat_rec

    return {
        "raw_dir": raw_dir,
        "entries": data.get("entries", []),
        "materials": data.get("materials", []),
        "by_part_mat": by_part_mat,
        "by_hash": by_hash,
        "by_recipe": by_recipe,
    }


def resolve_material_recipe(
    material_name: str,
    extras: dict[str, Any] | None,
    manifest_idx: dict[str, Any] | None,
) -> dict[str, Any] | None:
    """Resolve per-material fabric/stitch/decal recipe from `raw_textures/manifest.json`."""
    if not manifest_idx:
        return None
    by_recipe = manifest_idx.get("by_recipe") or {}
    if not by_recipe:
        return None
    ex = extras or {}
    part, idx, h8 = parse_material_key(material_name)
    if h8 is None:
        eh = ex.get("shader_name_hash")
        if isinstance(eh, str) and len(eh.strip()) == 8:
            h8 = eh.strip().lower()
    rec = by_recipe.get((part, idx, h8))
    if rec is not None:
        return rec
    if part is None:
        for (_, ridx, rh8), r in by_recipe.items():
            if ridx == idx and rh8 == h8:
                return r
    for (rpart, ridx, rh8), r in by_recipe.items():
        if (rpart is None or rpart == part) and rh8 == h8 and (idx is None or ridx == idx):
            return r
    return None


def evaluate_gradient3(stops: list[list[float]], g: float) -> tuple[float, float, float]:
    """Evaluate a 3-stop linear colour gradient at greyscale position `g` in `[0, 1]`."""
    gc = max(0.0, min(1.0, float(g)))
    s0, s1, s2 = stops[0], stops[1], stops[2]
    if gc < 0.5:
        t = gc * 2.0
        return (
            s0[0] + (s1[0] - s0[0]) * t,
            s0[1] + (s1[1] - s0[1]) * t,
            s0[2] + (s1[2] - s0[2]) * t,
        )
    t = (gc - 0.5) * 2.0
    return (
        s1[0] + (s2[0] - s1[0]) * t,
        s1[1] + (s2[1] - s1[1]) * t,
        s1[2] + (s2[2] - s1[2]) * t,
    )


def hsv_ink_word_to_rgb(word_hex: str) -> tuple[float, float, float, float]:
    """Decode a decoration HSV+alpha ink word (`0xAAVVSSHH`) to linear `(r, g, b, alpha)`."""
    try:
        w = int(str(word_hex).strip(), 16)
    except ValueError:
        return (0.0, 0.0, 0.0, 0.0)
    h = ((w & 0xFF) / 255.0) * 6.0
    s = ((w >> 8) & 0xFF) / 255.0
    v = ((w >> 16) & 0xFF) / 255.0
    a = ((w >> 24) & 0xFF) / 255.0
    if a <= 0.0:
        return (0.0, 0.0, 0.0, 0.0)
    hi = int(math.floor(h)) % 6
    f = h - math.floor(h)
    p = v * (1.0 - s)
    q = v * (1.0 - s * f)
    t = v * (1.0 - s * (1.0 - f))
    r, g, b = [
        (v, t, p),
        (q, v, p),
        (p, v, t),
        (p, q, v),
        (t, p, v),
        (v, p, q),
    ][hi]

    def to_lin(c: float) -> float:
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4

    return (to_lin(r), to_lin(g), to_lin(b), a)


def uv_map_name_for_index(uv_names: list[str], index: int) -> str:
    """Resolve a Blender mesh UV layer name for glTF `TEXCOORD_<index>`."""
    if 0 <= index < len(uv_names):
        return uv_names[index]
    return "UVMap" if index == 0 else f"UVMap.{index:03d}"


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


def ensure_group_gradient3() -> Any:
    """Create (or return existing) `SixNG_Raw_Gradient3` 3-stop linear gradient node group."""
    existing = bpy.data.node_groups.get(GROUP_GRADIENT3)
    if existing is not None:
        return existing

    ng = bpy.data.node_groups.new(GROUP_GRADIENT3, "ShaderNodeTree")
    _add_socket(ng, "Color", "OUTPUT", "NodeSocketColor")
    _add_socket(ng, "Value", "INPUT", "NodeSocketFloat", 0.5, 0.0, 1.0)
    _add_socket(ng, "Stop 0", "INPUT", "NodeSocketColor", (0.05, 0.05, 0.05, 1.0))
    _add_socket(ng, "Stop 1", "INPUT", "NodeSocketColor", (0.5, 0.5, 0.5, 1.0))
    _add_socket(ng, "Stop 2", "INPUT", "NodeSocketColor", (0.95, 0.95, 0.95, 1.0))

    gi = ng.nodes.new("NodeGroupInput")
    gi.location = (-720, 0)
    go = ng.nodes.new("NodeGroupOutput")
    go.location = (540, 0)

    # Low segment: t_lo = clamp(2 * g, 0, 1)
    mul2 = ng.nodes.new("ShaderNodeMath")
    mul2.operation = "MULTIPLY"
    mul2.use_clamp = True
    mul2.inputs[1].default_value = 2.0
    mul2.location = (-440, 200)
    ng.links.new(gi.outputs["Value"], mul2.inputs[0])

    mix_lo = ng.nodes.new("ShaderNodeMix")
    mix_lo.data_type = "RGBA"
    mix_lo.location = (-160, 160)
    ng.links.new(mul2.outputs["Value"], mix_lo.inputs[0])
    ng.links.new(gi.outputs["Stop 0"], mix_lo.inputs[6])
    ng.links.new(gi.outputs["Stop 1"], mix_lo.inputs[7])

    # High segment: t_hi = clamp(2 * g - 1, 0, 1)
    sub_half = ng.nodes.new("ShaderNodeMath")
    sub_half.operation = "SUBTRACT"
    sub_half.inputs[1].default_value = 0.5
    sub_half.location = (-440, -60)
    ng.links.new(gi.outputs["Value"], sub_half.inputs[0])

    mul2_hi = ng.nodes.new("ShaderNodeMath")
    mul2_hi.operation = "MULTIPLY"
    mul2_hi.use_clamp = True
    mul2_hi.inputs[1].default_value = 2.0
    mul2_hi.location = (-260, -60)
    ng.links.new(sub_half.outputs["Value"], mul2_hi.inputs[0])

    mix_hi = ng.nodes.new("ShaderNodeMix")
    mix_hi.data_type = "RGBA"
    mix_hi.location = (-40, -100)
    ng.links.new(mul2_hi.outputs["Value"], mix_hi.inputs[0])
    ng.links.new(gi.outputs["Stop 1"], mix_hi.inputs[6])
    ng.links.new(gi.outputs["Stop 2"], mix_hi.inputs[7])

    # Select low vs high at g >= 0.5
    gt = ng.nodes.new("ShaderNodeMath")
    gt.operation = "GREATER_THAN"
    gt.inputs[1].default_value = 0.5
    gt.location = (-40, 280)
    ng.links.new(gi.outputs["Value"], gt.inputs[0])

    mix_out = ng.nodes.new("ShaderNodeMix")
    mix_out.data_type = "RGBA"
    mix_out.location = (240, 60)
    ng.links.new(gt.outputs["Value"], mix_out.inputs[0])
    ng.links.new(mix_lo.outputs[2], mix_out.inputs[6])
    ng.links.new(mix_hi.outputs[2], mix_out.inputs[7])
    ng.links.new(mix_out.outputs[2], go.inputs["Color"])
    return ng


def ensure_group_stitch_overlay() -> Any:
    """Create (or return existing) `SixNG_Raw_StitchOverlay` native `TEXCOORD_2` stitch & zipper group."""
    existing = bpy.data.node_groups.get(GROUP_STITCH_OVERLAY)
    if existing is not None:
        return existing

    grad_grp = ensure_group_gradient3()
    ng = bpy.data.node_groups.new(GROUP_STITCH_OVERLAY, "ShaderNodeTree")
    _add_socket(ng, "Base Color", "OUTPUT", "NodeSocketColor")
    _add_socket(ng, "Metallic", "OUTPUT", "NodeSocketFloat")
    _add_socket(ng, "Roughness", "OUTPUT", "NodeSocketFloat")
    _add_socket(ng, "Normal Map", "OUTPUT", "NodeSocketColor")
    _add_socket(ng, "Alpha", "OUTPUT", "NodeSocketFloat")

    _add_socket(ng, "Base Color", "INPUT", "NodeSocketColor", (0.5, 0.5, 0.5, 1.0))
    _add_socket(ng, "Base Metallic", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Base Roughness", "INPUT", "NodeSocketFloat", 0.7, 0.0, 1.0)
    _add_socket(ng, "Base Normal Map", "INPUT", "NodeSocketColor", (0.5, 0.5, 1.0, 1.0))
    _add_socket(ng, "Base Alpha", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)
    _add_socket(ng, "UV2", "INPUT", "NodeSocketVector", (0.0, 0.0, 0.0))
    _add_socket(ng, "Stitch Diffuse", "INPUT", "NodeSocketColor", (0.0, 0.5, 0.0, 1.0))
    _add_socket(ng, "Stitch Alpha", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Stitch MA", "INPUT", "NodeSocketColor", (0.0, 0.8, 0.0, 1.0))
    _add_socket(ng, "Stitch Normal", "INPUT", "NodeSocketColor", (0.5, 0.5, 1.0, 1.0))
    _add_socket(ng, "Blend", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)
    _add_socket(ng, "Tint0 Alpha", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Tint0 Stop0", "INPUT", "NodeSocketColor", (0.05, 0.05, 0.05, 1.0))
    _add_socket(ng, "Tint0 Stop1", "INPUT", "NodeSocketColor", (0.3, 0.3, 0.3, 1.0))
    _add_socket(ng, "Tint0 Stop2", "INPUT", "NodeSocketColor", (0.7, 0.7, 0.7, 1.0))
    _add_socket(ng, "Tint1 Alpha", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Tint1 Stop0", "INPUT", "NodeSocketColor", (0.05, 0.05, 0.05, 1.0))
    _add_socket(ng, "Tint1 Stop1", "INPUT", "NodeSocketColor", (0.2, 0.2, 0.2, 1.0))
    _add_socket(ng, "Tint1 Stop2", "INPUT", "NodeSocketColor", (0.5, 0.5, 0.5, 1.0))
    _add_socket(ng, "Tint2 Alpha", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Tint2 Stop0", "INPUT", "NodeSocketColor", (0.1, 0.1, 0.1, 1.0))
    _add_socket(ng, "Tint2 Stop1", "INPUT", "NodeSocketColor", (0.6, 0.6, 0.6, 1.0))
    _add_socket(ng, "Tint2 Stop2", "INPUT", "NodeSocketColor", (0.95, 0.95, 0.95, 1.0))
    _add_socket(ng, "Enable Open Zipper Cutout", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)

    gi = ng.nodes.new("NodeGroupInput")
    gi.location = (-1300, 0)
    go = ng.nodes.new("NodeGroupOutput")
    go.location = (900, 0)

    sep_d = ng.nodes.new("ShaderNodeSeparateColor")
    sep_d.location = (-960, 240)
    ng.links.new(gi.outputs["Stitch Diffuse"], sep_d.inputs["Color"])

    sep_ma = ng.nodes.new("ShaderNodeSeparateColor")
    sep_ma.location = (-960, -160)
    ng.links.new(gi.outputs["Stitch MA"], sep_ma.inputs["Color"])

    # weight = clamp(Blend * Stitch Alpha, 0, 1)
    weight = ng.nodes.new("ShaderNodeMath")
    weight.operation = "MULTIPLY"
    weight.use_clamp = True
    weight.location = (-680, 420)
    ng.links.new(gi.outputs["Blend"], weight.inputs[0])
    ng.links.new(gi.outputs["Stitch Alpha"], weight.inputs[1])

    # Evaluate tint0 / tint1 / tint2 3-stop gradients at g = Stitch Diffuse.G
    g0 = ng.nodes.new("ShaderNodeGroup")
    g0.node_tree = grad_grp
    g0.location = (-660, 220)
    ng.links.new(sep_d.outputs["Green"], g0.inputs["Value"])
    ng.links.new(gi.outputs["Tint0 Stop0"], g0.inputs["Stop 0"])
    ng.links.new(gi.outputs["Tint0 Stop1"], g0.inputs["Stop 1"])
    ng.links.new(gi.outputs["Tint0 Stop2"], g0.inputs["Stop 2"])

    g1 = ng.nodes.new("ShaderNodeGroup")
    g1.node_tree = grad_grp
    g1.location = (-660, 20)
    ng.links.new(sep_d.outputs["Green"], g1.inputs["Value"])
    ng.links.new(gi.outputs["Tint1 Stop0"], g1.inputs["Stop 0"])
    ng.links.new(gi.outputs["Tint1 Stop1"], g1.inputs["Stop 1"])
    ng.links.new(gi.outputs["Tint1 Stop2"], g1.inputs["Stop 2"])

    g2 = ng.nodes.new("ShaderNodeGroup")
    g2.node_tree = grad_grp
    g2.location = (-660, -180)
    ng.links.new(sep_d.outputs["Green"], g2.inputs["Value"])
    ng.links.new(gi.outputs["Tint2 Stop0"], g2.inputs["Stop 0"])
    ng.links.new(gi.outputs["Tint2 Stop1"], g2.inputs["Stop 1"])
    ng.links.new(gi.outputs["Tint2 Stop2"], g2.inputs["Stop 2"])

    # S = mix(grey, g0, Tint0 Alpha)
    grey_col = ng.nodes.new("ShaderNodeCombineColor")
    grey_col.location = (-660, 340)
    for ch in ("Red", "Green", "Blue"):
        ng.links.new(sep_d.outputs["Green"], grey_col.inputs[ch])

    m0 = ng.nodes.new("ShaderNodeMix")
    m0.data_type = "RGBA"
    m0.location = (-340, 260)
    ng.links.new(gi.outputs["Tint0 Alpha"], m0.inputs[0])
    ng.links.new(grey_col.outputs["Color"], m0.inputs[6])
    ng.links.new(g0.outputs["Color"], m0.inputs[7])

    # S = mix(S, g1, Tint1 Alpha * R)
    t1 = ng.nodes.new("ShaderNodeMath")
    t1.operation = "MULTIPLY"
    t1.use_clamp = True
    t1.location = (-340, 60)
    ng.links.new(gi.outputs["Tint1 Alpha"], t1.inputs[0])
    ng.links.new(sep_d.outputs["Red"], t1.inputs[1])

    m1 = ng.nodes.new("ShaderNodeMix")
    m1.data_type = "RGBA"
    m1.location = (-100, 220)
    ng.links.new(t1.outputs["Value"], m1.inputs[0])
    ng.links.new(m0.outputs[2], m1.inputs[6])
    ng.links.new(g1.outputs["Color"], m1.inputs[7])

    # S = mix(S, g2, Tint2 Alpha * B)
    t2 = ng.nodes.new("ShaderNodeMath")
    t2.operation = "MULTIPLY"
    t2.use_clamp = True
    t2.location = (-100, 0)
    ng.links.new(gi.outputs["Tint2 Alpha"], t2.inputs[0])
    ng.links.new(sep_d.outputs["Blue"], t2.inputs[1])

    m2 = ng.nodes.new("ShaderNodeMix")
    m2.data_type = "RGBA"
    m2.location = (140, 220)
    ng.links.new(t2.outputs["Value"], m2.inputs[0])
    ng.links.new(m1.outputs[2], m2.inputs[6])
    ng.links.new(g2.outputs["Color"], m2.inputs[7])

    # Gate albedo blend on Tint0 Alpha > 0
    has_t0 = ng.nodes.new("ShaderNodeMath")
    has_t0.operation = "GREATER_THAN"
    has_t0.inputs[1].default_value = 0.001
    has_t0.location = (140, 420)
    ng.links.new(gi.outputs["Tint0 Alpha"], has_t0.inputs[0])

    col_w = ng.nodes.new("ShaderNodeMath")
    col_w.operation = "MULTIPLY"
    col_w.use_clamp = True
    col_w.location = (360, 400)
    ng.links.new(weight.outputs["Value"], col_w.inputs[0])
    ng.links.new(has_t0.outputs["Value"], col_w.inputs[1])

    out_col = ng.nodes.new("ShaderNodeMix")
    out_col.data_type = "RGBA"
    out_col.location = (580, 280)
    ng.links.new(col_w.outputs["Value"], out_col.inputs[0])
    ng.links.new(gi.outputs["Base Color"], out_col.inputs[6])
    ng.links.new(m2.outputs[2], out_col.inputs[7])

    # Metallic (ma.R), Roughness (ma.G), Normal map lerp
    out_metal = ng.nodes.new("ShaderNodeMix")
    out_metal.data_type = "FLOAT"
    out_metal.location = (580, 60)
    ng.links.new(weight.outputs["Value"], out_metal.inputs[0])
    ng.links.new(gi.outputs["Base Metallic"], out_metal.inputs[2])
    ng.links.new(sep_ma.outputs["Red"], out_metal.inputs[3])

    out_rough = ng.nodes.new("ShaderNodeMix")
    out_rough.data_type = "FLOAT"
    out_rough.location = (580, -100)
    ng.links.new(weight.outputs["Value"], out_rough.inputs[0])
    ng.links.new(gi.outputs["Base Roughness"], out_rough.inputs[2])
    ng.links.new(sep_ma.outputs["Green"], out_rough.inputs[3])

    out_nrm = ng.nodes.new("ShaderNodeMix")
    out_nrm.data_type = "RGBA"
    out_nrm.location = (580, -280)
    ng.links.new(weight.outputs["Value"], out_nrm.inputs[0])
    ng.links.new(gi.outputs["Base Normal Map"], out_nrm.inputs[6])
    ng.links.new(gi.outputs["Stitch Normal"], out_nrm.inputs[7])

    # Open-zipper cutout alpha: when fract(UV2.x) lies in one of the 3 open-zipper
    # strips ([0.904..0.918], [0.935..0.949], [0.966..0.976]), drive Alpha from Stitch Alpha.
    sep_uv2 = ng.nodes.new("ShaderNodeSeparateXYZ")
    sep_uv2.location = (-960, -480)
    ng.links.new(gi.outputs["UV2"], sep_uv2.inputs["Vector"])

    u2_frac = ng.nodes.new("ShaderNodeMath")
    u2_frac.operation = "FRACT"
    u2_frac.location = (-740, -480)
    ng.links.new(sep_uv2.outputs["X"], u2_frac.inputs[0])

    def _band_mask(lo: float, hi: float, y_pos: float) -> Any:
        gt_lo = ng.nodes.new("ShaderNodeMath")
        gt_lo.operation = "GREATER_THAN"
        gt_lo.inputs[1].default_value = lo
        gt_lo.location = (-500, y_pos)
        ng.links.new(u2_frac.outputs["Value"], gt_lo.inputs[0])

        lt_hi = ng.nodes.new("ShaderNodeMath")
        lt_hi.operation = "LESS_THAN"
        lt_hi.inputs[1].default_value = hi
        lt_hi.location = (-500, y_pos - 120)
        ng.links.new(u2_frac.outputs["Value"], lt_hi.inputs[0])

        prod = ng.nodes.new("ShaderNodeMath")
        prod.operation = "MULTIPLY"
        prod.location = (-280, y_pos - 60)
        ng.links.new(gt_lo.outputs["Value"], prod.inputs[0])
        ng.links.new(lt_hi.outputs["Value"], prod.inputs[1])
        return prod

    b0 = _band_mask(0.904, 0.918, -420)
    b1 = _band_mask(0.935, 0.949, -680)
    b2 = _band_mask(0.966, 0.976, -940)

    or01 = ng.nodes.new("ShaderNodeMath")
    or01.operation = "MAXIMUM"
    or01.location = (-40, -560)
    ng.links.new(b0.outputs["Value"], or01.inputs[0])
    ng.links.new(b1.outputs["Value"], or01.inputs[1])

    or_all = ng.nodes.new("ShaderNodeMath")
    or_all.operation = "MAXIMUM"
    or_all.location = (160, -640)
    ng.links.new(or01.outputs["Value"], or_all.inputs[0])
    ng.links.new(b2.outputs["Value"], or_all.inputs[1])

    cut_en = ng.nodes.new("ShaderNodeMath")
    cut_en.operation = "MULTIPLY"
    cut_en.use_clamp = True
    cut_en.location = (360, -600)
    ng.links.new(or_all.outputs["Value"], cut_en.inputs[0])
    ng.links.new(gi.outputs["Enable Open Zipper Cutout"], cut_en.inputs[1])

    out_alpha = ng.nodes.new("ShaderNodeMix")
    out_alpha.data_type = "FLOAT"
    out_alpha.location = (580, -520)
    ng.links.new(cut_en.outputs["Value"], out_alpha.inputs[0])
    ng.links.new(gi.outputs["Base Alpha"], out_alpha.inputs[2])
    ng.links.new(gi.outputs["Stitch Alpha"], out_alpha.inputs[3])

    ng.links.new(out_col.outputs[2], go.inputs["Base Color"])
    ng.links.new(out_metal.outputs[0], go.inputs["Metallic"])
    ng.links.new(out_rough.outputs[0], go.inputs["Roughness"])
    ng.links.new(out_nrm.outputs[2], go.inputs["Normal Map"])
    ng.links.new(out_alpha.outputs[0], go.inputs["Alpha"])
    return ng


def ensure_group_decal_overlay() -> Any:
    """Create (or return existing) `SixNG_Raw_DecalOverlay` decal & melanin-blended tattoo node group."""
    existing = bpy.data.node_groups.get(GROUP_DECAL_OVERLAY)
    if existing is not None:
        return existing

    ng = bpy.data.node_groups.new(GROUP_DECAL_OVERLAY, "ShaderNodeTree")
    _add_socket(ng, "Color", "OUTPUT", "NodeSocketColor")
    _add_socket(ng, "Base Color", "INPUT", "NodeSocketColor", (0.5, 0.5, 0.5, 1.0))
    _add_socket(ng, "Decal Color", "INPUT", "NodeSocketColor", (0.0, 0.0, 0.0, 1.0))
    _add_socket(ng, "Decal Alpha", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)
    _add_socket(ng, "Opacity", "INPUT", "NodeSocketFloat", 1.0, 0.0, 1.0)
    _add_socket(ng, "Skin Blend", "INPUT", "NodeSocketFloat", 0.0, 0.0, 1.0)

    gi = ng.nodes.new("NodeGroupInput")
    gi.location = (-760, 0)
    go = ng.nodes.new("NodeGroupOutput")
    go.location = (600, 0)

    # skin_mod = lerp(1.0, Base Color, Skin Blend)
    skin_mod = ng.nodes.new("ShaderNodeMix")
    skin_mod.data_type = "RGBA"
    skin_mod.inputs[6].default_value = (1.0, 1.0, 1.0, 1.0)
    skin_mod.location = (-400, 160)
    ng.links.new(gi.outputs["Skin Blend"], skin_mod.inputs[0])
    ng.links.new(gi.outputs["Base Color"], skin_mod.inputs[7])

    # ink_filtered = Decal Color * skin_mod
    ink_mul = ng.nodes.new("ShaderNodeMix")
    ink_mul.data_type = "RGBA"
    ink_mul.blend_type = "MULTIPLY"
    ink_mul.inputs[0].default_value = 1.0
    ink_mul.location = (-120, 120)
    ng.links.new(gi.outputs["Decal Color"], ink_mul.inputs[6])
    ng.links.new(skin_mod.outputs[2], ink_mul.inputs[7])

    # eff_alpha = clamp(Decal Alpha * Opacity, 0, 1)
    eff_a = ng.nodes.new("ShaderNodeMath")
    eff_a.operation = "MULTIPLY"
    eff_a.use_clamp = True
    eff_a.location = (-120, -140)
    ng.links.new(gi.outputs["Decal Alpha"], eff_a.inputs[0])
    ng.links.new(gi.outputs["Opacity"], eff_a.inputs[1])

    out_mix = ng.nodes.new("ShaderNodeMix")
    out_mix.data_type = "RGBA"
    out_mix.location = (240, 40)
    ng.links.new(eff_a.outputs["Value"], out_mix.inputs[0])
    ng.links.new(gi.outputs["Base Color"], out_mix.inputs[6])
    ng.links.new(ink_mul.outputs[2], out_mix.inputs[7])

    ng.links.new(out_mix.outputs[2], go.inputs["Color"])
    return ng


def ensure_all_groups() -> dict[str, Any]:
    """Create or fetch all reusable SixNG raw shader node groups."""
    return {
        "standard_pbr": ensure_group_standard_pbr(),
        "muv": ensure_group_muv(),
        "ped_skin": ensure_group_ped_skin(),
        "ped_eye": ensure_group_ped_eye(),
        "gradient3": ensure_group_gradient3(),
        "stitch_overlay": ensure_group_stitch_overlay(),
        "decal_overlay": ensure_group_decal_overlay(),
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


def _mesh_uv_names_for_material(mat: Any) -> list[str]:
    if bpy is None:
        return []
    for obj in bpy.data.objects:
        if obj.type == "MESH" and obj.data is not None:
            if any(m is mat for m in obj.data.materials):
                return [uv.name for uv in obj.data.uv_layers]
    return []


def _wire_procedural_fabric_recipe(
    nt: Any,
    fabric_rec: dict[str, Any],
    raw_dir: Path,
    groups: dict[str, Any],
    resolved: dict[str, Path],
    uv_names: list[str],
    spec_node: Any | None,
) -> tuple[Any | None, Any | None, Any | None]:
    """Build procedural multi-sub-material fabric tinting on `TEXCOORD_1` from manifest recipe.

    Returns `(color_socket, roughness_socket, metallic_socket)`.
    """
    subs = [s for s in (fabric_rec.get("subs") or []) if isinstance(s, dict) and s.get("stops_a")]
    if not subs:
        return (None, None, None)

    grad_grp = groups["gradient3"]
    uv1_node = nt.nodes.new("ShaderNodeUVMap")
    uv1_node.uv_map = uv_map_name_for_index(uv_names, 1)
    uv1_node.label = "Fabric UV1"
    uv1_node.location = (-2200, 400)

    # Sub-material index selector: `materialid.R * 63` when available, else sub 0.
    sub_id_sock = None
    if "materialid" in resolved and resolved["materialid"].is_file():
        mid_img = _load_image(resolved["materialid"], "Non-Color")
        mid_tex = _add_tex_node(nt, mid_img, "Raw materialid", -1960, 760)
        mid_tex.interpolation = "Closest"
        sep_mid = nt.nodes.new("ShaderNodeSeparateColor")
        sep_mid.location = (-1660, 760)
        nt.links.new(mid_tex.outputs["Color"], sep_mid.inputs["Color"])
        mul63 = nt.nodes.new("ShaderNodeMath")
        mul63.operation = "MULTIPLY"
        mul63.inputs[1].default_value = 63.0
        mul63.location = (-1460, 760)
        nt.links.new(sep_mid.outputs["Red"], mul63.inputs[0])
        sub_id_sock = mul63.outputs["Value"]

    spec_r_sock = None
    albedo_var = float(fabric_rec.get("albedo_variation_blend") or 0.0)
    if spec_node is not None and albedo_var > 1e-4:
        sep_sp = nt.nodes.new("ShaderNodeSeparateColor")
        sep_sp.location = (-1660, 560)
        nt.links.new(spec_node.outputs["Color"], sep_sp.inputs["Color"])
        var_mul = nt.nodes.new("ShaderNodeMath")
        var_mul.operation = "MULTIPLY"
        var_mul.use_clamp = True
        var_mul.inputs[1].default_value = albedo_var
        var_mul.location = (-1460, 560)
        nt.links.new(sep_sp.outputs["Red"], var_mul.inputs[0])
        spec_r_sock = var_mul.outputs["Value"]

    cur_col = None
    cur_rough = None
    cur_metal = None

    for idx_pos, sub in enumerate(subs):
        s_idx = int(sub.get("index", idx_pos))
        y_off = 520 - idx_pos * 340
        stops_a = sub["stops_a"]
        tile = sub.get("tile") or {}
        surf = sub.get("surface") or {}

        # Scale & rotate UV1 for this sub-material's tile.
        scale = float(tile.get("scale") or 1.0)
        rot_deg = float(tile.get("rotation_deg") or 0.0)
        mapping = nt.nodes.new("ShaderNodeMapping")
        mapping.location = (-1920, y_off)
        mapping.inputs["Scale"].default_value = (scale, scale, 1.0)
        mapping.inputs["Rotation"].default_value = (0.0, 0.0, math.radians(rot_deg))
        nt.links.new(uv1_node.outputs["UV"], mapping.inputs["Vector"])

        g_sock = None
        tile_r_sock = None
        tile_b_sock = None
        rel_mat = tile.get("material_map")
        if isinstance(rel_mat, str) and (raw_dir / rel_mat).is_file():
            t_img = _load_image(raw_dir / rel_mat, "Non-Color")
            t_node = _add_tex_node(nt, t_img, f"Sub{s_idx} tilematerialmap", -1660, y_off)
            nt.links.new(mapping.outputs["Vector"], t_node.inputs["Vector"])
            sep_t = nt.nodes.new("ShaderNodeSeparateColor")
            sep_t.location = (-1380, y_off)
            nt.links.new(t_node.outputs["Color"], sep_t.inputs["Color"])
            tile_r_sock = sep_t.outputs["Red"]
            g_sock = sep_t.outputs["Green"]
            tile_b_sock = sep_t.outputs["Blue"]

        grad_a = nt.nodes.new("ShaderNodeGroup")
        grad_a.node_tree = grad_grp
        grad_a.label = f"Sub{s_idx} Tint A"
        grad_a.location = (-1140, y_off + 60)
        grad_a.inputs["Stop 0"].default_value = (*stops_a[0], 1.0)
        grad_a.inputs["Stop 1"].default_value = (*stops_a[1], 1.0)
        grad_a.inputs["Stop 2"].default_value = (*stops_a[2], 1.0)
        if g_sock is not None:
            nt.links.new(g_sock, grad_a.inputs["Value"])
        else:
            grad_a.inputs["Value"].default_value = 0.5
        sub_col = grad_a.outputs["Color"]

        # Optional Colour Set B wear blend
        stops_b = sub.get("stops_b")
        if stops_b and spec_r_sock is not None:
            grad_b = nt.nodes.new("ShaderNodeGroup")
            grad_b.node_tree = grad_grp
            grad_b.label = f"Sub{s_idx} Tint B"
            grad_b.location = (-1140, y_off - 100)
            grad_b.inputs["Stop 0"].default_value = (*stops_b[0], 1.0)
            grad_b.inputs["Stop 1"].default_value = (*stops_b[1], 1.0)
            grad_b.inputs["Stop 2"].default_value = (*stops_b[2], 1.0)
            if g_sock is not None:
                nt.links.new(g_sock, grad_b.inputs["Value"])
            mix_ab = nt.nodes.new("ShaderNodeMix")
            mix_ab.data_type = "RGBA"
            mix_ab.location = (-900, y_off + 40)
            nt.links.new(spec_r_sock, mix_ab.inputs[0])
            nt.links.new(sub_col, mix_ab.inputs[6])
            nt.links.new(grad_b.outputs["Color"], mix_ab.inputs[7])
            sub_col = mix_ab.outputs[2]

        # Optional tint-mask layers (`tintmaskmap_*`)
        for l_idx, layer in enumerate(sub.get("tint_masks") or []):
            rel_mask = layer.get("mask_map")
            l_stops = layer.get("stops_a")
            l_w = float(layer.get("weight_a") or 0.0)
            if not (isinstance(rel_mask, str) and l_stops and l_w > 1e-4 and (raw_dir / rel_mask).is_file()):
                continue
            l_scale = layer.get("scale") or [1.0, 1.0]
            l_shift = layer.get("shift") or [0.0, 0.0]
            l_rot = float(layer.get("rotation_deg") or 0.0)
            l_map = nt.nodes.new("ShaderNodeMapping")
            l_map.location = (-1920, y_off - 140 - l_idx * 80)
            l_map.inputs["Scale"].default_value = (float(l_scale[0]), float(l_scale[1]), 1.0)
            l_map.inputs["Location"].default_value = (float(l_shift[0]), float(l_shift[1]), 0.0)
            l_map.inputs["Rotation"].default_value = (0.0, 0.0, math.radians(l_rot))
            nt.links.new(uv1_node.outputs["UV"], l_map.inputs["Vector"])

            m_img = _load_image(raw_dir / rel_mask, "Non-Color")
            m_node = _add_tex_node(nt, m_img, f"Sub{s_idx} TintMask{l_idx}", -1660, y_off - 140 - l_idx * 80)
            nt.links.new(l_map.outputs["Vector"], m_node.inputs["Vector"])
            mask_val = m_node.outputs["Color"]
            sep_m = nt.nodes.new("ShaderNodeSeparateColor")
            sep_m.location = (-1380, y_off - 140 - l_idx * 80)
            nt.links.new(mask_val, sep_m.inputs["Color"])
            m_sock = sep_m.outputs["Red"]
            if layer.get("invert"):
                inv = nt.nodes.new("ShaderNodeMath")
                inv.operation = "SUBTRACT"
                inv.inputs[0].default_value = 1.0
                inv.location = (-1220, y_off - 140 - l_idx * 80)
                nt.links.new(m_sock, inv.inputs[1])
                m_sock = inv.outputs["Value"]
            mw = nt.nodes.new("ShaderNodeMath")
            mw.operation = "MULTIPLY"
            mw.use_clamp = True
            mw.inputs[1].default_value = l_w
            mw.location = (-1040, y_off - 140 - l_idx * 80)
            nt.links.new(m_sock, mw.inputs[0])

            lg = nt.nodes.new("ShaderNodeGroup")
            lg.node_tree = grad_grp
            lg.location = (-1040, y_off - 240 - l_idx * 80)
            lg.inputs["Stop 0"].default_value = (*l_stops[0], 1.0)
            lg.inputs["Stop 1"].default_value = (*l_stops[1], 1.0)
            lg.inputs["Stop 2"].default_value = (*l_stops[2], 1.0)
            if g_sock is not None:
                nt.links.new(g_sock, lg.inputs["Value"])

            lmix = nt.nodes.new("ShaderNodeMix")
            lmix.data_type = "RGBA"
            lmix.location = (-780, y_off + 20)
            nt.links.new(mw.outputs["Value"], lmix.inputs[0])
            nt.links.new(sub_col, lmix.inputs[6])
            nt.links.new(lg.outputs["Color"], lmix.inputs[7])
            sub_col = lmix.outputs[2]

        # Roughness & Metallic for this sub-material
        r_mult = float(surf.get("roughness_mult") or 0.7)
        if tile_r_sock is not None:
            rm = nt.nodes.new("ShaderNodeMath")
            rm.operation = "MULTIPLY"
            rm.use_clamp = True
            rm.inputs[1].default_value = r_mult
            rm.location = (-900, y_off - 120)
            nt.links.new(tile_r_sock, rm.inputs[0])
            sub_rough = rm.outputs["Value"]
        else:
            rv = nt.nodes.new("ShaderNodeValue")
            rv.outputs[0].default_value = r_mult
            rv.location = (-900, y_off - 120)
            sub_rough = rv.outputs[0]

        if surf.get("metal_from_tile_b") and tile_b_sock is not None:
            sub_metal = tile_b_sock
        else:
            mv = nt.nodes.new("ShaderNodeValue")
            mv.outputs[0].default_value = float(surf.get("metallic") or 0.0)
            mv.location = (-900, y_off - 200)
            sub_metal = mv.outputs[0]

        if cur_col is None or sub_id_sock is None:
            cur_col = sub_col
            cur_rough = sub_rough
            cur_metal = sub_metal
            if sub_id_sock is None:
                break
        else:
            cmp = nt.nodes.new("ShaderNodeMath")
            cmp.operation = "COMPARE"
            cmp.inputs[1].default_value = float(s_idx)
            cmp.inputs[2].default_value = 0.49
            cmp.location = (-680, y_off + 120)
            nt.links.new(sub_id_sock, cmp.inputs[0])

            mc = nt.nodes.new("ShaderNodeMix")
            mc.data_type = "RGBA"
            mc.location = (-520, y_off + 60)
            nt.links.new(cmp.outputs["Value"], mc.inputs[0])
            nt.links.new(cur_col, mc.inputs[6])
            nt.links.new(sub_col, mc.inputs[7])
            cur_col = mc.outputs[2]

            mr = nt.nodes.new("ShaderNodeMix")
            mr.data_type = "FLOAT"
            mr.location = (-520, y_off - 80)
            nt.links.new(cmp.outputs["Value"], mr.inputs[0])
            nt.links.new(cur_rough, mr.inputs[2])
            nt.links.new(sub_rough, mr.inputs[3])
            cur_rough = mr.outputs[0]

            mm = nt.nodes.new("ShaderNodeMix")
            mm.data_type = "FLOAT"
            mm.location = (-520, y_off - 180)
            nt.links.new(cmp.outputs["Value"], mm.inputs[0])
            nt.links.new(cur_metal, mm.inputs[2])
            nt.links.new(sub_metal, mm.inputs[3])
            cur_metal = mm.outputs[0]

    return (cur_col, cur_rough, cur_metal)


def _wire_stitch_overlay_recipe(
    nt: Any,
    mat: Any,
    stitches_rec: dict[str, Any],
    raw_dir: Path,
    groups: dict[str, Any],
    uv_names: list[str],
    grp_node: Any,
    base_col_sock: Any | None,
    base_rough_sock: Any | None,
    base_metal_sock: Any | None,
    base_nrm_sock: Any | None,
) -> bool:
    """Wire native `TEXCOORD_2` `SixNG_Raw_StitchOverlay` onto a garment material."""
    if not stitches_rec.get("active"):
        return False
    d_rel = stitches_rec.get("diffuse")
    ma_rel = stitches_rec.get("ma")
    n_rel = stitches_rec.get("normal")
    if not (isinstance(d_rel, str) and (raw_dir / d_rel).is_file()):
        return False

    st_node = nt.nodes.new("ShaderNodeGroup")
    st_node.node_tree = groups["stitch_overlay"]
    st_node.label = GROUP_STITCH_OVERLAY
    st_node.location = (-120, 260)

    uv2_node = nt.nodes.new("ShaderNodeUVMap")
    uv2_node.uv_map = uv_map_name_for_index(uv_names, int(stitches_rec.get("uv_channel", 2)))
    uv2_node.label = "Stitch UV2"
    uv2_node.location = (-740, 620)
    nt.links.new(uv2_node.outputs["UV"], st_node.inputs["UV2"])

    sd_img = _load_image(raw_dir / d_rel, "Non-Color")
    sd_tex = _add_tex_node(nt, sd_img, "Stitch Diffuse (UV2)", -460, 660)
    nt.links.new(uv2_node.outputs["UV"], sd_tex.inputs["Vector"])
    nt.links.new(sd_tex.outputs["Color"], st_node.inputs["Stitch Diffuse"])
    nt.links.new(sd_tex.outputs["Alpha"], st_node.inputs["Stitch Alpha"])

    if isinstance(ma_rel, str) and (raw_dir / ma_rel).is_file():
        sma_img = _load_image(raw_dir / ma_rel, "Non-Color")
        sma_tex = _add_tex_node(nt, sma_img, "Stitch MA (UV2)", -460, 440)
        nt.links.new(uv2_node.outputs["UV"], sma_tex.inputs["Vector"])
        nt.links.new(sma_tex.outputs["Color"], st_node.inputs["Stitch MA"])

    if isinstance(n_rel, str) and (raw_dir / n_rel).is_file():
        sn_img = _load_image(raw_dir / n_rel, "Non-Color")
        sn_tex = _add_tex_node(nt, sn_img, "Stitch Normal (UV2)", -460, 220)
        nt.links.new(uv2_node.outputs["UV"], sn_tex.inputs["Vector"])
        nt.links.new(sn_tex.outputs["Color"], st_node.inputs["Stitch Normal"])

    st_node.inputs["Blend"].default_value = float(stitches_rec.get("blend") or 1.0)
    tints = stitches_rec.get("tints") or []
    for ti in range(3):
        t = tints[ti] if ti < len(tints) else None
        if isinstance(t, dict) and t.get("stops_linear"):
            st_node.inputs[f"Tint{ti} Alpha"].default_value = float(t.get("alpha") or 0.0)
            stops = t["stops_linear"]
            for si in range(3):
                st_node.inputs[f"Tint{ti} Stop{si}"].default_value = (*stops[si], 1.0)

    if base_col_sock is not None:
        nt.links.new(base_col_sock, st_node.inputs["Base Color"])
    if base_metal_sock is not None:
        nt.links.new(base_metal_sock, st_node.inputs["Base Metallic"])
    if base_rough_sock is not None:
        nt.links.new(base_rough_sock, st_node.inputs["Base Roughness"])
    if base_nrm_sock is not None:
        nt.links.new(base_nrm_sock, st_node.inputs["Base Normal Map"])

    nt.links.new(st_node.outputs["Base Color"], grp_node.inputs["Base Color"])
    if "Base Metallic" in grp_node.inputs:
        nt.links.new(st_node.outputs["Metallic"], grp_node.inputs["Base Metallic"])
    if "Base Roughness" in grp_node.inputs:
        nt.links.new(st_node.outputs["Roughness"], grp_node.inputs["Base Roughness"])
    if "Normal Map" in grp_node.inputs:
        nt.links.new(st_node.outputs["Normal Map"], grp_node.inputs["Normal Map"])
        if "Normal Strength" in grp_node.inputs:
            grp_node.inputs["Normal Strength"].default_value = 1.0
    if "Alpha" in grp_node.inputs:
        nt.links.new(st_node.outputs["Alpha"], grp_node.inputs["Alpha"])
    # Enable alpha-clip cutoff in Blender EEVEE/Viewport for crisp open zippers.
    if hasattr(mat, "blend_method"):
        try:
            mat.blend_method = "CLIP"
            mat.alpha_threshold = 0.5
        except Exception:
            pass
    return True


def _wire_decal_layers_recipe(
    nt: Any,
    decals_rec: dict[str, Any],
    raw_dir: Path,
    groups: dict[str, Any],
    uv_names: list[str],
    base_col_sock: Any | None,
) -> tuple[Any | None, int]:
    """Chain `SixNG_Raw_DecalOverlay` nodes for active projected decal layers."""
    layers = [l for l in (decals_rec.get("layers") or []) if isinstance(l, dict) and not l.get("is_mask")]
    if not layers or base_col_sock is None:
        return (base_col_sock, 0)

    cur_sock = base_col_sock
    wired = 0
    for idx, layer in enumerate(layers):
        rel = layer.get("file")
        if not (isinstance(rel, str) and (raw_dir / rel).is_file()):
            continue
        d_img = _load_image(raw_dir / rel, "sRGB")
        uv_node = nt.nodes.new("ShaderNodeUVMap")
        uv_node.uv_map = uv_map_name_for_index(uv_names, int(layer.get("uv_set", decals_rec.get("uv_channel", 0))))
        uv_node.location = (-860, -560 - idx * 240)
        d_tex = _add_tex_node(nt, d_img, f"Decal {idx}", -600, -560 - idx * 240)
        d_tex.extension = "CLIP"
        nt.links.new(uv_node.outputs["UV"], d_tex.inputs["Vector"])

        ov = nt.nodes.new("ShaderNodeGroup")
        ov.node_tree = groups["decal_overlay"]
        ov.label = f"{GROUP_DECAL_OVERLAY}_{idx}"
        ov.location = (-260 + idx * 140, -520)
        ov.inputs["Opacity"].default_value = float(layer.get("opacity") or 1.0)
        ov.inputs["Skin Blend"].default_value = float(layer.get("skin_blend") or 0.0)
        nt.links.new(cur_sock, ov.inputs["Base Color"])
        nt.links.new(d_tex.outputs["Color"], ov.inputs["Decal Color"])
        nt.links.new(d_tex.outputs["Alpha"], ov.inputs["Decal Alpha"])
        cur_sock = ov.outputs["Color"]
        wired += 1
    return (cur_sock, wired)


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
    recipe = resolve_material_recipe(mat.name, extras, manifest_idx)
    raw_dir = manifest_idx["raw_dir"] if isinstance(manifest_idx, dict) else None
    uv_names = _mesh_uv_names_for_material(mat)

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
    n_node = None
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

    procedural_fabric = False
    procedural_stitches = False
    procedural_decals = 0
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
            fabric_rec = recipe.get("fabric") if isinstance(recipe, dict) else None
            p_col = bc_tex_node.outputs["Color"] if bc_tex_node is not None else None
            p_rough = None
            p_metal = None
            if (
                not keep_baked_albedo
                and isinstance(fabric_rec, dict)
                and raw_dir is not None
            ):
                fc, fr, fm = _wire_procedural_fabric_recipe(
                    nt, fabric_rec, raw_dir, groups, resolved, uv_names, spec_node
                )
                if fc is not None:
                    p_col, p_rough, p_metal = fc, fr, fm
                    nt.links.new(p_col, grp_node.inputs["Base Color"])
                    if p_rough is not None:
                        nt.links.new(p_rough, grp_node.inputs["Base Roughness"])
                    if p_metal is not None:
                        nt.links.new(p_metal, grp_node.inputs["Base Metallic"])
                    procedural_fabric = True
                    using_raw_albedo = True
            if (
                not keep_baked_albedo
                and isinstance(fabric_rec, dict)
                and isinstance(fabric_rec.get("stitches"), dict)
                and raw_dir is not None
            ):
                procedural_stitches = _wire_stitch_overlay_recipe(
                    nt,
                    mat,
                    fabric_rec["stitches"],
                    raw_dir,
                    groups,
                    uv_names,
                    grp_node,
                    p_col,
                    p_rough,
                    p_metal,
                    n_node.outputs["Color"] if n_node is not None else None,
                )
            # Avoid double-applying curvature over an already-baked fabric texture.
            grp_node.inputs["Curvature Strength"].default_value = (
                1.0 if (using_raw_albedo or procedural_fabric) else 0.0
            )

    if (
        not keep_baked_albedo
        and isinstance(recipe, dict)
        and isinstance(recipe.get("decals"), dict)
        and raw_dir is not None
    ):
        bc_in = grp_node.inputs.get("Base Color")
        if bc_in is not None and bc_in.is_linked:
            src_col = bc_in.links[0].from_socket
            new_col, procedural_decals = _wire_decal_layers_recipe(
                nt, recipe["decals"], raw_dir, groups, uv_names, src_col
            )
            if procedural_decals > 0 and new_col is not None:
                nt.links.new(new_col, bc_in)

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
        "procedural_fabric": procedural_fabric,
        "procedural_stitches": procedural_stitches,
        "procedural_decals": procedural_decals,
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
