#!/usr/bin/env python3
"""one_material_glb.py — the same scene with one material instead of 2000.

The cubes example gives every cube its own `MeshLambertMaterial` (a different
colour each), so its GLB carries 2000 materials and 2000 meshes. That makes it
a good probe for one question the matrix has to answer: **is midori's per-frame
cost driven by the number of objects, or by the number of materials?**

This rewrites a GLB so every primitive points at material 0 and the other
materials are dropped. Nodes, meshes, geometry and the BIN chunk are untouched,
so the picture differs only in colour while the object count is identical.

    python3 tools/one_material_glb.py scenes/threejs/webgl_interactive_cubes/cubes.glb \
        scenes/threejs/perf-one-material/cubes.glb

Two artefacts are produced: the GLB and nothing else. The BIN chunk is copied
byte for byte, which is asserted before writing.

Exit codes: 0 written / 1 the input is not the shape this can rewrite / 2 bad
arguments.
"""

from __future__ import annotations

import argparse
import json
import struct
import sys
from pathlib import Path

EXIT_OK = 0
EXIT_UNUSABLE = 1
EXIT_ARGS = 2

JSON_CHUNK = 0x4E4F534A
BIN_CHUNK = 0x004E4942


def chunks(raw: bytes) -> tuple[dict, bytes]:
    """The GLB's JSON document and its BIN chunk, or a refusal."""
    if raw[:4] != b"glTF":
        raise ValueError("not a GLB")
    length = struct.unpack_from("<I", raw, 8)[0]
    if length != len(raw):
        raise ValueError(f"the header says {length} bytes and the file is {len(raw)}")
    document, binary, offset = None, b"", 12
    while offset + 8 <= len(raw):
        size, kind = struct.unpack_from("<II", raw, offset)
        body = raw[offset + 8 : offset + 8 + size]
        if len(body) != size:
            raise ValueError(f"a chunk claims {size} bytes and carries {len(body)}")
        if kind == JSON_CHUNK:
            document = json.loads(body)
        elif kind == BIN_CHUNK:
            binary = body
        offset += 8 + size
    if document is None:
        raise ValueError("no JSON chunk")
    return document, binary


def write_glb(document: dict, binary: bytes) -> bytes:
    """A GLB carrying `document` and `binary`, padded the way the spec asks."""
    blob = json.dumps(document, separators=(",", ":")).encode()
    blob += b" " * ((4 - len(blob) % 4) % 4)
    body = binary + b"\0" * ((4 - len(binary) % 4) % 4)
    total = 12 + 8 + len(blob) + (8 + len(body) if body else 0)
    out = bytearray(b"glTF" + struct.pack("<II", 2, total))
    out += struct.pack("<II", len(blob), JSON_CHUNK) + blob
    if body:
        out += struct.pack("<II", len(body), BIN_CHUNK) + body
    return bytes(out)


def share_meshes(document: dict) -> dict:
    """Point every node at mesh 0, so the whole scene shares one geometry.

    The cubes example's export already shares its accessors (four of them for
    2000 meshes), but glTF still defines 2000 *meshes*, and an engine that
    makes one asset per mesh then has 2000 vertex buffers where three.js has
    one geometry.
    """
    meshes = document.get("meshes") or []
    if not meshes:
        raise ValueError("the input has no meshes to share")
    for node in document.get("nodes", []):
        if "mesh" in node:
            node["mesh"] = 0
    document["meshes"] = [meshes[0]]
    return document


def keep_nodes(document: dict, count: int) -> dict:
    """Keep only the first `count` objects, so the object count is a dial.

    GLTFExporter puts the whole cloud under one root, so the list to trim is
    that root's `children`; a file that instead lists many roots is trimmed at
    the scene. Either way the node table stays as it is, so every remaining
    index still means the same object.
    """
    nodes = document.get("nodes") or []
    scenes = document.get("scenes") or []
    if not scenes:
        raise ValueError("the input has no scene to trim")
    roots = scenes[0].get("nodes") or []
    where = nodes[roots[0]].get("children") if len(roots) == 1 and roots[0] < len(nodes) else None
    target = where if where is not None else roots
    if not target:
        raise ValueError("the input has nothing to trim")
    if count < 1 or count > len(target):
        raise ValueError(f"{count} objects are not between 1 and {len(target)}")
    if where is not None:
        nodes[roots[0]]["children"] = target[:count]
    else:
        scenes[0]["nodes"] = target[:count]
    return document


def collapse(document: dict) -> dict:
    """Point every primitive at material 0 and keep only that material."""
    materials = document.get("materials") or []
    if not materials:
        raise ValueError("the input has no materials to collapse")
    for mesh in document.get("meshes", []):
        for primitive in mesh.get("primitives", []):
            primitive["material"] = 0
    document["materials"] = [materials[0]]
    if "extensionsUsed" in document:
        document["extensionsUsed"] = [e for e in document["extensionsUsed"] if e in (materials[0].get("extensions") or {})]
        if not document["extensionsUsed"]:
            del document["extensionsUsed"]
    return document


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("source", type=Path, nargs="?", help="the GLB to rewrite (required unless --selftest)")
    parser.add_argument("out", type=Path, nargs="?", help="where the rewritten GLB goes")
    parser.add_argument("--nodes", type=int, help="keep only the first N root nodes")
    parser.add_argument("--share-meshes", action="store_true",
                        help="also make every node point at mesh 0")
    parser.add_argument("--selftest", action="store_true")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    if arguments.source is None or arguments.out is None:
        parser.error("source and out are required")
    try:
        raw = arguments.source.read_bytes()
        document, binary = chunks(raw)
        collapsed = collapse(json.loads(json.dumps(document)))
        if arguments.share_meshes:
            collapsed = share_meshes(collapsed)
        if arguments.nodes is not None:
            collapsed = keep_nodes(collapsed, arguments.nodes)
    except (OSError, ValueError, KeyError, TypeError, struct.error) as error:
        print(f"one-material: {arguments.source}: {error}", file=sys.stderr)
        return EXIT_UNUSABLE
    arguments.out.parent.mkdir(parents=True, exist_ok=True)
    arguments.out.write_bytes(write_glb(collapsed, binary))
    _, again = chunks(arguments.out.read_bytes())
    if again != binary:
        print("one-material: the BIN chunk changed, which it must not", file=sys.stderr)
        return EXIT_UNUSABLE
    print(f"one-material: {len(document.get('materials') or [])} materials -> 1, "
          f"{len(document.get('nodes', []))} nodes kept, BIN byte-identical ({len(binary)} bytes)")
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # A miniature GLB with three materials and three primitives.
    document = {
        "asset": {"version": "2.0"},
        "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [0.1, 0.2, 0.3, 1]}},
                      {"pbrMetallicRoughness": {"baseColorFactor": [0.4, 0.5, 0.6, 1]}},
                      {"extensions": {"MIDORI_materials_lambert": {}}, "pbrMetallicRoughness": {}}],
        "meshes": [{"primitives": [{"attributes": {}, "material": 0}]},
                   {"primitives": [{"attributes": {}, "material": 1}]},
                   {"primitives": [{"attributes": {}, "material": 2}]}],
        "nodes": [{"name": f"n{i}", "mesh": i} for i in range(3)],
        "extensionsUsed": ["MIDORI_materials_lambert"],
    }
    binary = bytes(range(64))
    once = collapse(json.loads(json.dumps(document)))
    expect(len(once["materials"]) == 1, "one material survives")
    expect({m["primitives"][0]["material"] for m in once["meshes"]} == {0}, "every primitive points at it")
    expect([n["mesh"] for n in once["nodes"]] == [0, 1, 2], "the nodes still name their own meshes")
    expect("extensionsUsed" not in once, "an extension only the dropped materials used goes too")
    shared = share_meshes(json.loads(json.dumps(once)))
    expect(len(shared["meshes"]) == 1, "one mesh survives")
    expect({n["mesh"] for n in shared["nodes"] if "mesh" in n} == {0}, "every node points at it")
    expect([n["name"] for n in shared["nodes"]] == ["n0", "n1", "n2"], "the nodes themselves stay")
    many_roots = {"asset": {"version": "2.0"}, "scenes": [{"nodes": [0, 1, 2, 3]}],
                  "nodes": [{"mesh": 0}] * 4}
    trimmed = keep_nodes(json.loads(json.dumps(many_roots)), 2)
    expect(trimmed["scenes"][0]["nodes"] == [0, 1], "trimming keeps the first roots")
    expect(len(trimmed["nodes"]) == 4, "and leaves the node table alone, so indices still mean the same")
    # The exporter's shape: one root holding the cloud.
    one_root = {"asset": {"version": "2.0"}, "scenes": [{"nodes": [0]}],
                "nodes": [{"children": [1, 2, 3, 4]}, {"mesh": 0}, {"mesh": 0}, {"mesh": 0}, {"mesh": 0}]}
    trimmed = keep_nodes(json.loads(json.dumps(one_root)), 3)
    expect(trimmed["nodes"][0]["children"] == [1, 2, 3], "one root's children are the objects to trim")
    expect(len(trimmed["nodes"]) == 5, "and the node table still has every object")
    for bad in (0, 5):
        try:
            keep_nodes(json.loads(json.dumps(one_root)), bad)
            refused = False
        except ValueError:
            refused = True
        expect(refused, f"asking for {bad} objects out of four is refused")

    # The round trip keeps the BIN chunk and the JSON readable.
    raw = write_glb(once, binary)
    again, again_binary = chunks(raw)
    expect(again_binary == binary, "the BIN chunk survives the round trip")
    expect(len(again["materials"]) == 1, "and so does the collapsed material list")
    expect(struct.unpack_from("<I", raw, 8)[0] == len(raw), "the header length is the file length")

    # Refusals: a not-GLB and a material-less document.
    for bad, what in ((b"not a glb", "a file that is not a GLB"),
                      (write_glb({"asset": {"version": "2.0"}, "meshes": []}, b""), "a document with no materials")):
        try:
            chunks(bad) if what.endswith("GLB") else collapse(chunks(bad)[0])
            refused = False
        except ValueError:
            refused = True
        expect(refused, f"{what} is refused")
    print(f"one-material selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
