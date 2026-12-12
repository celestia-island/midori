#!/usr/bin/env python3
"""Externalise a GLB's embedded image as a file reference.

GLTFExporter re-encodes every texture as PNG and embeds it; a 4096x2048
photo becomes a 9.4 MB GLB where the original JPEG is 0.75 MB — and the PNG
is a re-encoding of what the browser decoded, so it is no more faithful than
the original bytes. This rewrites the GLB so its image says
`{ "uri": "<file>" }` instead of a bufferView, trims the BIN chunk, and
fixes the header lengths. The geometry and material are untouched; the
pixels are the original file's.

Usage: `python3 tools/glb_external_texture.py in.glb out.glb image.jpg
--flip-v` (the image is referenced by its basename from the GLB's directory
— put the file next to the output). `--selftest` round-trips a synthetic GLB.

`--flip-v` is for three.js textures: GLTFExporter embeds a flipY texture's
image turned upside down (measured on the panorama: its PNG is the original
flipped vertically, MAD 0.0), because three.js's flipY textures sample v = 0
at the image's top while glTF's uv convention puts it at the bottom. Rather
than re-encoding the original image flipped, this rewrites the mesh's
TEXCOORD_0 as `v -> 1 - v` and keeps the original bytes — same pixels, a
pure data transform on the accessor.
"""

from __future__ import annotations

import argparse
import json
import struct
import sys
from pathlib import Path

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

GLB_MAGIC = 0x46546C67
CHUNK_JSON = 0x4E4F534A
CHUNK_BIN = 0x004E4942


def read_glb(data: bytes) -> tuple[dict, bytes]:
    magic, _version, _length = struct.unpack_from("<III", data, 0)
    if magic != GLB_MAGIC:
        raise ValueError("not a GLB (bad magic)")
    offset = 12
    doc: dict = {}
    bin_chunk = b""
    while offset < len(data):
        length, kind = struct.unpack_from("<II", data, offset)
        body = data[offset + 8 : offset + 8 + length]
        if kind == CHUNK_JSON:
            doc = json.loads(body.decode("utf-8"))
        elif kind == CHUNK_BIN:
            bin_chunk = body
        offset += 8 + length
    return doc, bin_chunk


def write_glb(doc: dict, bin_chunk: bytes) -> bytes:
    json_bytes = json.dumps(doc, separators=(",", ":")).encode("utf-8")
    json_bytes += b" " * ((4 - len(json_bytes) % 4) % 4)
    parts = [struct.pack("<II", len(json_bytes), CHUNK_JSON), json_bytes]
    if bin_chunk:
        padded = bin_chunk + b"\x00" * ((4 - len(bin_chunk) % 4) % 4)
        parts.append(struct.pack("<II", len(padded), CHUNK_BIN))
        parts.append(padded)
    total = 12 + sum(len(p) for p in parts)
    return struct.pack("<III", GLB_MAGIC, 2, total) + b"".join(parts)


def flip_texcoord_v(doc: dict, bin_chunk: bytes) -> tuple[dict, bytes]:
    """Rewrites every TEXCOORD_0 accessor as `v -> 1 - v`, in place in the BIN."""
    data = bytearray(bin_chunk)
    flipped = 0
    for mesh in doc.get("meshes", []):
        for primitive in mesh.get("primitives", []):
            index = primitive.get("attributes", {}).get("TEXCOORD_0")
            if index is None:
                continue
            accessor = doc["accessors"][index]
            view = doc["bufferViews"][accessor["bufferView"]]
            start = view.get("byteOffset", 0) + accessor.get("byteOffset", 0)
            stride = view.get("byteStride") or 8
            if accessor.get("componentType") != 5126 or accessor.get("type") != "VEC2":
                raise ValueError("TEXCOORD_0 is not a VEC2 of f32")
            for i in range(accessor["count"]):
                at = start + i * stride + 4
                (v,) = struct.unpack_from("<f", data, at)
                struct.pack_into("<f", data, at, 1.0 - v)
                flipped += 1
    return doc, bytes(data), flipped


def extract_images(data: bytes, flip_v: bool = False) -> tuple[bytes, list[tuple[str, bytes]]]:
    """Writes every embedded image out as a file (`<n>.png` / `<n>.jpg`) and
    references it — for a GLB whose textures are runtime canvases (the cube
    panorama splits an atlas into six), where there is no original file to
    keep and the exporter's lossless re-encode is the faithful bytes.
    Returns the GLB and the (name, bytes) pairs to write beside it."""
    doc, bin_chunk = read_glb(data)
    if flip_v:
        doc, bin_chunk, _ = flip_texcoord_v(doc, bin_chunk)
    images = doc.get("images", [])
    files: list[tuple[str, bytes]] = []
    drop: set[int] = set()
    for i, image in enumerate(images):
        view = image.get("bufferView")
        if view is None:
            continue
        drop.add(view)
        bv = doc["bufferViews"][view]
        start = bv.get("byteOffset", 0)
        blob = bin_chunk[start : start + bv["byteLength"]]
        ext = "jpg" if image.get("mimeType") == "image/jpeg" else "png"
        name = f"{i}.{ext}"
        files.append((name, blob))
        image.pop("bufferView", None)
        image.pop("mimeType", None)
        image["uri"] = name
    out_bytes, _ = _trim_to_references(doc, bin_chunk, drop)
    return out_bytes, files


def _trim_to_references(doc: dict, bin_chunk: bytes, drop: set[int]) -> tuple[bytes, int]:
    """The bufferView dropping and BIN trimming of `externalise`, for a
    document whose images already carry URIs: `drop` are the views the images
    used to own."""
    views = doc.get("bufferViews", [])
    used: set[int] = set()
    for accessor in doc.get("accessors", []):
        for key in ("bufferView", "sparseIndicesBufferView", "sparseValuesBufferView"):
            if key in accessor:
                used.add(accessor[key])
    keep = [i for i in range(len(views)) if i not in drop or i in used]
    remap = {old: new for new, old in enumerate(keep)}
    new_views = []
    for old in keep:
        view = dict(views[old])
        view["byteOffset"] = view.get("byteOffset", 0)
        new_views.append(view)
    end = max((v["byteOffset"] + v["byteLength"] for v in new_views), default=0)
    for accessor in doc.get("accessors", []):
        for key in ("bufferView", "sparseIndicesBufferView", "sparseValuesBufferView"):
            if key in accessor:
                accessor[key] = remap[accessor[key]]
    if new_views:
        doc["bufferViews"] = new_views
    else:
        doc.pop("bufferViews", None)
    if doc.get("buffers"):
        doc["buffers"][0]["byteLength"] = end
        if end == 0:
            doc.pop("buffers", None)
            doc.pop("bufferViews", None)
    return write_glb(doc, bin_chunk[:end]), 0


def externalise(data: bytes, image_name: str, flip_v: bool = False) -> tuple[bytes, int]:
    """Rewrites every embedded image as `uri: image_name`; returns the GLB and
    how many images were externalised. bufferViews no longer referenced are
    dropped and the BIN chunk trimmed (in practice the exporter makes one
    bufferView per image; a shared one would be kept, since the references
    are counted before anything is removed)."""
    doc, bin_chunk = read_glb(data)
    if flip_v:
        doc, bin_chunk, _ = flip_texcoord_v(doc, bin_chunk)
    images = doc.get("images", [])
    if not images:
        raise ValueError("the GLB has no images")
    views = doc.get("bufferViews", [])
    drop: set[int] = set()
    count = 0
    for image in images:
        view = image.pop("bufferView", None)
        image.pop("mimeType", None)
        if view is not None:
            drop.add(view)
        image["uri"] = image_name
        count += 1
    # Which bufferViews are still referenced, by anything other than images?
    used: set[int] = set()
    for accessor in doc.get("accessors", []):
        for key in ("bufferView", "sparseIndicesBufferView", "sparseValuesBufferView"):
            if key in accessor:
                used.add(accessor[key])
    keep = [i for i in range(len(views)) if i not in drop or i in used]
    # Reindex the kept views, trimming the BIN to the last kept byte.
    remap = {old: new for new, old in enumerate(keep)}
    new_views = []
    for old in keep:
        view = dict(views[old])
        view["byteOffset"] = view.get("byteOffset", 0)
        new_views.append(view)
    end = max((v["byteOffset"] + v["byteLength"] for v in new_views), default=0)
    for accessor in doc.get("accessors", []):
        for key in ("bufferView", "sparseIndicesBufferView", "sparseValuesBufferView"):
            if key in accessor:
                accessor[key] = remap[accessor[key]]
    if new_views:
        doc["bufferViews"] = new_views
    else:
        doc.pop("bufferViews", None)
    if doc.get("buffers"):
        doc["buffers"][0]["byteLength"] = end
        if end == 0:
            doc.pop("buffers", None)
            new_views = []
            doc.pop("bufferViews", None)
    return write_glb(doc, bin_chunk[:end]), count


def selftest() -> int:
    checks = 0

    def expect(cond: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not cond:
            print(f"✗ glb_external_texture selftest: {what}")
            raise SystemExit(EXIT_FAILED)

    # A synthetic GLB: one POSITION accessor (12 bytes) and one image (4 bytes)
    # as two bufferViews over one buffer.
    doc = {
        "asset": {"version": "2.0"},
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "material": 0}]}],
        "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}],
        "textures": [{"source": 0}],
        "images": [{"bufferView": 1, "mimeType": "image/png"}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3"}],
        "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 12}, {"buffer": 0, "byteOffset": 12, "byteLength": 4}],
        "buffers": [{"byteLength": 16}],
    }
    glb = write_glb(doc, bytes(range(16)))
    out, count = externalise(glb, "photo.jpg")
    out_doc, out_bin = read_glb(out)
    expect(count == 1, "one image externalised")
    expect(out_doc["images"] == [{"uri": "photo.jpg"}], "the image is a URI now, with no mimeType left behind")
    expect(len(out_doc["bufferViews"]) == 1 and out_doc["bufferViews"][0]["byteLength"] == 12, "the image's view is dropped, the geometry's kept")
    expect(out_doc["accessors"][0]["bufferView"] == 0, "the accessor's view index still points at its view")
    expect(out_doc["buffers"][0]["byteLength"] == 12 and len(out_bin) == 12, "the buffer is trimmed to the geometry")
    expect(out_doc["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["index"] == 0, "the material still points at its texture")
    expect(len(out) == 12 + 8 + len(json.dumps(out_doc, separators=(",", ":")).encode()) + (4 - len(json.dumps(out_doc, separators=(",", ":")).encode()) % 4) % 4 + 8 + 12, "the header's total length is right")
    expect((len(out) - 12 - 8 - ((len(json.dumps(out_doc, separators=(",", ':')).encode()) + 3) // 4 * 4) - 8) == 12, "the BIN chunk is 4-byte aligned")
    # --flip-v: the uv accessor's v is rewritten in the BIN, the u untouched.
    import struct as _s
    doc_uv = dict(doc)
    doc_uv["meshes"] = [{"primitives": [{"attributes": {"POSITION": 0, "TEXCOORD_0": 1}, "material": 0}]}]
    doc_uv["accessors"] = [doc["accessors"][0], {"bufferView": 2, "componentType": 5126, "count": 2, "type": "VEC2"}]
    doc_uv["bufferViews"] = doc["bufferViews"] + [{"buffer": 0, "byteOffset": 16, "byteLength": 16}]
    doc_uv["buffers"] = [{"byteLength": 32}]
    blob = bytes(range(16)) + _s.pack("<4f", 0.25, 0.75, 0.5, 0.125)
    glb_uv = write_glb(doc_uv, blob)
    out_uv, _ = externalise(glb_uv, "photo.jpg", flip_v=True)
    doc_out, bin_out = read_glb(out_uv)
    uvs = _s.unpack("<4f", bin_out[doc_out["accessors"][1]["bufferView"] and doc_out["bufferViews"][doc_out["accessors"][1]["bufferView"]]["byteOffset"] :][:16])
    expect([round(v, 4) for v in uvs] == [0.25, 0.25, 0.5, 0.875], f"uv v flipped to 1 - v and u kept: {uvs}")
    # --extract: each embedded image becomes a file beside the GLB.
    out_x, files = extract_images(glb, flip_v=False)
    doc_x, _ = read_glb(out_x)
    expect(files == [("0.png", bytes(range(12, 16)))], f"the image's bytes come out as a file: {files}")
    expect(doc_x["images"] == [{"uri": "0.png"}], "and the GLB references it by name")
    expect("bufferViews" in doc_x and len(doc_x["bufferViews"]) == 1, "with only the geometry's view left")
    # A negative control: a GLB without images is refused, not silently passed.
    try:
        externalise(write_glb({"asset": {"version": "2.0"}}, b""), "x.jpg")
        expect(False, "a GLB without images is refused")
    except ValueError:
        expect(True, "a GLB without images is refused")
    print(f"glb_external_texture selftest: {checks} assertions passed")
    return EXIT_OK


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("glb", type=Path, nargs="?")
    parser.add_argument("out", type=Path, nargs="?")
    parser.add_argument("image", type=Path, nargs="?", help="the image file; the GLB references its basename")
    parser.add_argument("--flip-v", action="store_true", help="rewrite TEXCOORD_0 as v -> 1 - v (three.js flipY textures)")
    parser.add_argument("--extract", action="store_true", help="write each embedded image out as a file beside the GLB instead of naming one")
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args(argv)
    if args.selftest:
        return selftest()
    if not args.glb.is_file() or (not args.extract and not (args.image and args.image.is_file())):
        print("glb_external_texture: the GLB or the image is not on this host", file=sys.stderr)
        return EXIT_UNUSABLE
    if args.extract:
        try:
            out, files = extract_images(args.glb.read_bytes(), flip_v=args.flip_v)
        except (ValueError, KeyError, struct.error) as error:
            print(f"glb_external_texture: {error}", file=sys.stderr)
            return EXIT_FAILED
        args.out.parent.mkdir(parents=True, exist_ok=True)
        for name, blob in files:
            (args.out.parent / name).write_bytes(blob)
        args.out.write_bytes(out)
        print(f"glb_external_texture: extracted {len(files)} image(s) beside {args.out.name}; {len(out)} bytes")
        return EXIT_OK
    try:
        out, count = externalise(args.glb.read_bytes(), args.image.name, flip_v=args.flip_v)
    except (ValueError, KeyError, struct.error) as error:
        print(f"glb_external_texture: {error}", file=sys.stderr)
        return EXIT_FAILED
    args.out.write_bytes(out)
    print(f"glb_external_texture: {count} image(s) now reference {args.image.name}; {len(out)} bytes")
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
