#!/usr/bin/env python3
"""make_lit_glb — derive the lit twin of the three.js cube's unlit glTF.

`scenes/threejs/webgl_geometry_cube/crate.glb` is THREE.GLTFExporter's export
of the official cube: a `KHR_materials_unlit` material with a base-colour
texture. The `basic path refused` lane needs a model that reaches
`BasicMaterial::from_standard` and is turned away — a material with every
other property the shortcut accepts (texture, UV0, OPAQUE, no bias) and only
`unlit` missing. Removing the extension from that very file gives exactly
that, with nothing hand-copied into a binary.

    python3 tools/make_lit_glb.py            # write scenes/bench/lit-crate.glb
    python3 tools/make_lit_glb.py --check    # is the committed file still this tool's?
    python3 tools/make_lit_glb.py --selftest

The output differs from the source only in the JSON chunk: `extensions` is
dropped from material 0, and the JSON chunk is re-padded to four bytes. The
binary chunk (positions, normals, UVs, indices, the embedded PNG) is copied
byte for byte, so the lit twin has the same geometry and the same texture.

Exit codes: 0 written and matching / 1 the file would differ (with `--check`)
or the source is not the file this tool expects / 2 the arguments could not
be used.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "scenes/threejs/webgl_geometry_cube/crate.glb"
TARGET = ROOT / "scenes/bench/lit-crate.glb"
UNLIT = "KHR_materials_unlit"

EXIT_OK = 0
EXIT_DIFFERS = 1
EXIT_UNUSABLE = 2


class NotTheSource(Exception):
    """The source is not the unlit cube this tool derives from."""


def chunks(data: bytes) -> tuple[dict, bytes]:
    """The JSON document and the binary chunk of a GLB, checked."""
    if len(data) < 20 or data[:4] != b"glTF":
        raise NotTheSource("not a GLB (no magic)")
    version, length = struct.unpack_from("<II", data, 4)
    if version != 2 or length != len(data):
        raise NotTheSource(f"GLB version {version}, length {length} of {len(data)}")
    json_length, json_kind = struct.unpack_from("<II", data, 12)
    if json_kind != 0x4E4F534A:
        raise NotTheSource("the first chunk is not JSON")
    # Every way a truncated or corrupt chunk can surface — a JSON slice that
    # does not parse, a BIN header that is not there to unpack, a payload
    # shorter than its header says — is "not the source". A boundary check
    # before the parse would be redundant with these and impossible to test
    # on its own (measured: deleting it left the selftest green).
    try:
        document = json.loads(data[20 : 20 + json_length])
        bin_length, bin_kind = struct.unpack_from("<II", data, 20 + json_length)
        binary = data[20 + json_length + 8 : 20 + json_length + 8 + bin_length]
        declared = document["buffers"][0]["byteLength"]
    except (json.JSONDecodeError, UnicodeDecodeError, struct.error, KeyError, IndexError, TypeError) as error:
        raise NotTheSource(f"a chunk is truncated or corrupt: {type(error).__name__}: {error}") from None
    if bin_kind != 0x004E4942:
        raise NotTheSource("the second chunk is not BIN")
    if len(binary) != bin_length or declared != bin_length:
        raise NotTheSource("the binary chunk is not whole")
    return document, binary


def lit_bytes(source: bytes = SOURCE.read_bytes()) -> bytes:
    """The lit twin: the source with `KHR_materials_unlit` removed."""
    document, binary = chunks(source)
    materials = document.get("materials") or []
    if len(materials) != 1:
        raise NotTheSource(f"expected one material, found {len(materials)}")
    material = materials[0]
    extensions = material.get("extensions") or {}
    if UNLIT not in extensions:
        raise NotTheSource(f"material 0 has no {UNLIT}")
    if "baseColorTexture" not in material.get("pbrMetallicRoughness", {}):
        raise NotTheSource("material 0 has no base-colour texture")
    del extensions[UNLIT]
    if not extensions:
        del material["extensions"]
    document["asset"] = dict(document["asset"], generator="midori tools/make_lit_glb.py (unlit removed)")
    text = json.dumps(document, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    text += b" " * ((4 - len(text) % 4) % 4)
    total = 12 + 8 + len(text) + 8 + len(binary)
    out = bytearray()
    out += b"glTF" + struct.pack("<II", 2, total)
    out += struct.pack("<I", len(text)) + b"JSON" + text
    out += struct.pack("<I", len(binary)) + b"BIN\0" + binary
    return bytes(out)


def write(path: Path, data: bytes, check: bool) -> int:
    if check:
        if not path.is_file():
            print(f"make-lit-glb: {path} does not exist", file=sys.stderr)
            return EXIT_DIFFERS
        if path.read_bytes() != data:
            print(f"make-lit-glb: {path} is not what this tool writes", file=sys.stderr)
            return EXIT_DIFFERS
        print(f"make-lit-glb: {path} matches", file=sys.stderr)
        return EXIT_OK
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    print(f"make-lit-glb: wrote {path} ({len(data)} bytes)", file=sys.stderr)
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    source = SOURCE.read_bytes()
    lit = lit_bytes(source)
    src_doc, src_bin = chunks(source)
    lit_doc, lit_bin = chunks(lit)
    expect(lit[:4] == b"glTF" and struct.unpack_from("<I", lit, 4)[0] == 2, "the twin is a GLB 2")
    expect(struct.unpack_from("<I", lit, 8)[0] == len(lit), "its header length is its length")
    expect(lit_bin == src_bin, "the binary chunk is copied byte for byte")
    expect(UNLIT not in (lit_doc["materials"][0].get("extensions") or {}), "the unlit extension is gone")
    expect("baseColorTexture" in lit_doc["materials"][0]["pbrMetallicRoughness"], "the texture stays")
    expect(lit_doc["meshes"] == src_doc["meshes"], "the meshes stay")
    expect(lit_doc["accessors"] == src_doc["accessors"], "the accessors stay")
    expect(hashlib.sha256(lit_bytes(source)).digest() == hashlib.sha256(lit).digest(), "byte for byte")
    expect(lit != source, "and it is not the source")
    # The source must be the file this tool knows: an unlit textured cube.
    # Each control is a shape of corruption the parser must name rather than
    # let escape. The except has six arms; these five controls exercise the
    # three a corrupt GLB actually reaches on this path (UnicodeDecodeError,
    # JSONDecodeError, struct.error). KeyError / IndexError / TypeError guard
    # a structurally wrong-but-parseable document (no `buffers`, a top-level
    # array) and have no control here — they are listed so such a document is
    # refused rather than crashing, not because a fixture produces it.
    #
    # What the three length controls rewrite is the JSON *chunk* length at
    # offset 12; the GLB total length at offset 8 is left alone, so the
    # `length == len(data)` check still passes and the parser is reached.
    #   magic broken           -> "not a GLB", refused before any parse
    #   json chunk length huge  -> the slice overshoots into the BIN chunk and
    #                             json.loads dies decoding UTF-8 at the first
    #                             non-ASCII byte in the BIN payload, 0xbf 23
    #                             bytes in (UnicodeDecodeError)
    #   json chunk length one past the end -> identical: the slice is clamped
    #                             to the file end either way, so this is the
    #                             same arm with the same message, kept to show
    #                             the clamp rather than the huge value is what
    #                             matters
    #   json chunk length 99   -> the slice stops mid-key (`"node` of
    #                             `"nodes"`), a different arm (JSONDecodeError)
    #   file ends after JSON   -> self-consistent header, only the missing
    #                             BIN header gives it away (struct.error)
    for mutate, what in [
        (lambda d: b"XXXX" + d[4:], "not a GLB (no magic)"),
        (
            lambda d: d[:12] + struct.pack("<I", 0x7FFFFFFF) + d[16:],
            "truncated or corrupt",
        ),
        (
            lambda d: d[:12] + struct.pack("<I", len(d) - 20 + 1) + d[16:],
            "truncated or corrupt",
        ),
        (
            lambda d: d[:12] + struct.pack("<I", 99) + d[16:],
            "truncated or corrupt",
        ),
        # Self-consistent truncation: the header length, the JSON chunk and
        # the file all agree with a GLB that simply ends after its JSON — so
        # only the missing BIN header can give it away (struct.error). The
        # header length must be rewritten to match, or the first check
        # refuses it before the parse and the control proves nothing (R5
        # measured that arm as untested).
        (
            lambda d: (
                lambda cut: cut[:8] + struct.pack("<I", len(cut)) + cut[12:]
            )(
                d[: 20 + struct.unpack_from("<I", d, 12)[0]]
            ),
            "truncated or corrupt",
        ),
    ]:
        try:
            lit_bytes(mutate(source))
            raise AssertionError(f"{what!r} was accepted")
        except NotTheSource as error:
            checks += 1
            assert what in str(error), f"expected {what!r}, got {error}"
    # A file that is already lit (no unlit extension) is not a source.
    try:
        lit_bytes(lit)
        raise AssertionError("a file with no unlit extension was accepted as the source")
    except NotTheSource:
        checks += 1
    # The committed twin is what this tool writes from the committed source.
    expect(write(TARGET, lit, check=True) == EXIT_OK, "the committed lit-crate.glb matches")
    print(f"make-lit-glb selftest: {checks} checks", file=sys.stderr)
    return EXIT_OK


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=TARGET, help="where to write (default: scenes/bench/lit-crate.glb)")
    parser.add_argument("--check", action="store_true", help="only say whether the file matches")
    parser.add_argument("--selftest", action="store_true")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    try:
        data = lit_bytes()
    except NotTheSource as error:
        print(f"make-lit-glb: {SOURCE}: {error}", file=sys.stderr)
        return EXIT_DIFFERS
    # chunks() already turns every parse-shaped error (struct.error included)
    # into NotTheSource; what is left for here is the file itself being
    # unreadable. An arm for struct.error here would be dead code posing as a
    # guard (R15 measured it).
    except OSError as error:
        print(f"make-lit-glb: {SOURCE}: {error}", file=sys.stderr)
        return EXIT_UNUSABLE
    return write(arguments.out, data, arguments.check)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
