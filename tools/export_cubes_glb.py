#!/usr/bin/env python3
"""export_cubes_glb.py — the seeded cubes scene as a GLB, with Lambert marked.

`GLTFExporter` writes every material as PBR: a `MeshLambertMaterial` becomes
`metallicFactor 0, roughnessFactor 1`, which a PBR renderer draws with a
Burley diffuse lobe — measurably brighter than Lambert on slanted faces
(+13% in linear light at N.L = 0.5; grey-plane probe). midori needs to know
which materials were Lambert, so the export marks each with a custom
extension `MIDORI_materials_lambert`, which bevy_gltf hands to a
`GltfExtensionHandler::on_material` and midori turns into its Lambert path.

    python3 tools/export_cubes_glb.py --port 9333 --out scenes/threejs/webgl_interactive_cubes/cubes.glb

Two exporter traps, both measured: iterate a *snapshot* of `scene.children`
(moving a child out while iterating the same array skips every other cube:
1000 of 2000 came out), and mark the material through a copy of the mesh's
material so the live scene is not mutated.
"""

from __future__ import annotations

import argparse
import base64
import json
import struct
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import capture_cubes as cc  # noqa: E402

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2


def export(page: "cc.Page") -> bytes:
    glb_b64 = page.evaluate("""(async () => {
        const { GLTFExporter } = await import('/examples/jsm/exporters/GLTFExporter.js');
        const o = window.__official; const T = o.THREE;
        const root = new T.Group(); root.name = 'cubes';
        for (const c of [...o.scene.children]) if (c.isMesh) root.add(c);   // snapshot: see module doc
        const marked = root.children.filter(c => c.isMesh).map(c => {
            if (!c.material.isMeshLambertMaterial) return 0;
            // Mark through a copy: the live material stays the example's.
            const m = c.material.clone(); m.userData.gltfExtensions = { MIDORI_materials_lambert: {} }; c.material = m; return 1; });
        const out = await new GLTFExporter().parseAsync(root, { binary: true, includeCustomExtensions: true });
        const bytes = new Uint8Array(out); let s = '';
        for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
        return { b64: btoa(s), marked: marked.filter(Boolean).length };
    })()""")
    return base64.b64decode(glb_b64["b64"]), glb_b64["marked"]


def fold_texture_center(data: bytes, center: tuple[float, float]) -> bytes:
    """Fold a three.js texture's `center` into its glTF UV transform's offset.

    GLTFExporter (r185) writes `KHR_texture_transform` from a texture's
    offset, rotation and repeat and DROPS `texture.center`, which glTF has no
    field for. A texture rotated about a non-default centre therefore exports
    as a different picture — measured on `webgl_materials_texture_rotation`:
    the live frame against three.js reloading the export read MAD 11.5.

    three.js's own `Matrix3.setUvTransform(tx, ty, sx, sy, r, cx, cy)` puts the
    translation at `centre + offset - scale * R * centre` with
    `R = [[cos r, sin r], [-sin r, cos r]]`, and that is the offset glTF needs.
    With it folded in, three.js reloading the export read MAD 0.48 against the
    live frame — the MSAA difference alone.

    Applies to every KHR_texture_transform that carries a rotation; the
    texture's own offset is assumed zero (the common case in the examples).
    """
    import json
    import math
    import struct

    jl = int.from_bytes(data[12:16], "little")
    gltf = json.loads(data[20 : 20 + jl])
    body = data[20 + jl :]
    cx, cy = center
    patched = 0
    for material in gltf.get("materials", []):
        pbr = material.get("pbrMetallicRoughness", {})
        for slot in ("baseColorTexture", "metallicRoughnessTexture", "normalTexture", "emissiveTexture", "occlusionTexture"):
            for holder in [pbr.get(slot), material.get(slot)]:
                if not holder:
                    continue
                tr = (holder.get("extensions") or {}).get("KHR_texture_transform")
                if not tr or not tr.get("rotation"):
                    continue
                c, s_ = math.cos(tr["rotation"]), math.sin(tr["rotation"])
                sx, sy = tr.get("scale", [1.0, 1.0])
                ox, oy = tr.get("offset", [0.0, 0.0])
                tr["offset"] = [cx + ox - sx * (c * cx + s_ * cy), cy + oy - sy * (-s_ * cx + c * cy)]
                patched += 1
    if not patched:
        return data
    blob = json.dumps(gltf, separators=(",", ":")).encode("utf-8")
    blob += b" " * ((4 - len(blob)) % 4)
    out = struct.pack("<III", 0x46546C67, 2, 12 + 8 + len(blob) + len(body)) + struct.pack("<II", len(blob), 0x4E4F534A) + blob + body
    assert len(out) == 12 + 8 + len(blob) + len(body)
    return out


def glb_materials(path: Path) -> list[dict]:
    raw = path.read_bytes()
    if raw[:4] != b"glTF":
        raise ValueError(f"{path}: not a GLB")
    n = struct.unpack_from("<I", raw, 12)[0]
    document = json.loads(raw[20 : 20 + n])
    return document["materials"]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=9333)
    parser.add_argument("--harness", default=None,
                        help="the adapter page under harness/ whose scene to export "
                             "(default: whatever capture_cubes points at)")
    parser.add_argument("--out", type=Path, help="where the GLB goes (required unless --selftest)")
    parser.add_argument("--selftest", action="store_true")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    if arguments.out is None:
        parser.error("--out is required")
    try:
        if arguments.harness is not None:
            cc.URL = f"http://127.0.0.1:39491/harness/{arguments.harness}.html"
            cc.HARNESS = cc.RUNTIME / f"harness/{arguments.harness}.html"
            if not cc.HARNESS.is_file():
                print(f"export-cubes: {cc.HARNESS} is not there — set MIDORI_THREEJS_RUNTIME to the runtime root",
                      file=sys.stderr)
                return 2
        page = cc.Page(arguments.port, 1280, 720)
        try:
            page.load()
            data, marked = export(page)
        finally:
            page.close()
    except cc.CaptureFailed as error:
        print(f"export-cubes: {error}", file=sys.stderr)
        return EXIT_FAILED
    arguments.out.parent.mkdir(parents=True, exist_ok=True)
    arguments.out.write_bytes(data)
    materials = glb_materials(arguments.out)
    with_ext = sum(1 for m in materials if "MIDORI_materials_lambert" in (m.get("extensions") or {}))
    print(f"export-cubes: {len(materials)} materials, {with_ext} marked Lambert (the adapter reported {marked}); "
          f"{len(data)} bytes -> {arguments.out}")
    if with_ext != len(materials) or with_ext == 0:
        print("export-cubes: not every material carries the Lambert mark", file=sys.stderr)
        return EXIT_FAILED
    return EXIT_OK


def selftest() -> int:
    import json
    import math
    import struct

    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    def pack(g: dict) -> bytes:
        blob = json.dumps(g, separators=(",", ":")).encode()
        blob += b" " * ((4 - len(blob)) % 4)
        return struct.pack("<III", 0x46546C67, 2, 12 + 8 + len(blob)) + struct.pack("<II", len(blob), 0x4E4F534A) + blob

    def transform(data: bytes) -> dict:
        return json.loads(data[20 : 20 + int.from_bytes(data[12:16], "little")])["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["extensions"]["KHR_texture_transform"]

    # A 45-degree rotation about (0.5, 0.5) with repeat 0.25 — the
    # webgl_materials_texture_rotation state — folds to offset (0.3232, 0.5):
    # three.js's own Matrix3.setUvTransform translation.
    g = {"asset": {"version": "2.0"}, "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {
        "index": 0, "extensions": {"KHR_texture_transform": {"rotation": math.pi / 4, "scale": [0.25, 0.25]}}}}}]}
    tr = transform(fold_texture_center(pack(g), (0.5, 0.5)))
    expect(abs(tr["offset"][0] - (0.5 - 0.25 * math.cos(math.pi / 4))) < 1e-12 and abs(tr["offset"][1] - 0.5) < 1e-12,
           f"a centre of (0.5, 0.5) under a 45-degree repeat-0.25 rotation folds to offset (0.3232, 0.5), got {tr['offset']}")
    expect(tr["rotation"] == math.pi / 4 and tr["scale"] == [0.25, 0.25], "rotation and scale are untouched")
    # A transform without rotation is left alone, byte for byte.
    g2 = {"asset": {"version": "2.0"}, "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {
        "index": 0, "extensions": {"KHR_texture_transform": {"scale": [2.0, 2.0]}}}}}]}
    expect(fold_texture_center(pack(g2), (0.5, 0.5)) == pack(g2), "no rotation, no change")
    # The centre at the origin is a no-op: offset stays zero.
    tr0 = transform(fold_texture_center(pack(g), (0.0, 0.0)))
    expect(all(abs(v) < 1e-12 for v in tr0["offset"]), f"a centre at the origin folds to a zero offset, got {tr0['offset']}")

    glb = Path(__file__).resolve().parent.parent / "scenes/threejs/webgl_interactive_cubes/cubes.glb"
    if glb.is_file():
        materials = glb_materials(glb)
        expect(len(materials) == 2000, f"the committed GLB has 2000 materials, found {len(materials)}")
        marked = [m for m in materials if "MIDORI_materials_lambert" in (m.get("extensions") or {})]
        expect(len(marked) == 2000, f"every material is marked Lambert, found {len(marked)} of {len(materials)}")
        expect(all(m["pbrMetallicRoughness"]["metallicFactor"] == 0 and m["pbrMetallicRoughness"]["roughnessFactor"] == 1 for m in materials),
               "each is the exporter's PBR spelling of Lambert: metallic 0, roughness 1")
    else:
        print("export-cubes selftest: cubes.glb not on this host; its checks skipped", file=sys.stderr)
    print(f"export-cubes selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
