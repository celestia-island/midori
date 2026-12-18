#!/usr/bin/env python3
"""The skybox probe: `[camera.skybox]` against three.js `scene.background`.

three.js has two spellings of a sky behind the scene, and midori must draw
what three.js draws for each:

* six cube faces (`CubeTextureLoader` order +x, -x, +y, -y, +z, -z) — and
  three.js's WebGLBackground draws a FILE cube through `diag(-1, 1, 1)`
  (`WebGLBackground.js`, `_m`): mirrored in x. So looking along +x shows
  the -x file. Measured on a cube whose files are one colour each with a
  bright top half and a dark bottom half: three.js reads +x green (the nx
  file), -x red, +z magenta, -z cyan, upper bright and lower dark in every
  one of them.
* one equirectangular image (`EquirectangularReflectionMapping`), drawn with
  `equirectUv` and no mirror: +x reads the image's u = 0.5 band.

midori draws both with one mechanism: the engine resamples six faces into an
equirect image (the x mirror folded in) and the model plugin hangs a
double-sided sphere of the SKYBOX mode behind the scene, whose shader is
three.js's `equirectUv` verbatim. Bevy's own `Skybox` node is not used: in
this engine's headless render-to-texture path its ray directions are wrong
for every view but +x (the -x view showed the +x face's bottom above the -x
face's top), and right only in the windowed path — every still and board
here is headless.

The readings: for each of the four side directions, the upper and lower
pixels (rows 8 and 56 of 64) must equal three.js's within one level — that
is the face AND its orientation. The centre pixel sits on the bright/dark
boundary at the horizon, where the two engines filter across a texel edge
differently (three.js blends nearer the bright side); it is bounded loosely
and the difference is recorded, not hidden.

Usage: `--port 9333` renders the eight scenes; `--selftest` reads the
committed frames and the recipe. Exit 0 only when every reading passes.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
PROBE = ROOT / "scenes/threejs/skybox-probe"
# The binary this probe drives, from the development host's build tree — a
# clone has no such file. MIDORI_BIN points the probe at another build.
BINARY = Path(os.environ.get("MIDORI_BIN", "/mnt/work/target-midori/debug/midori"))

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

# The asymmetric cube (round 60): six faces of four distinct quadrants, read
# on a 3x3 hue grid from six views in three.js (reference/three-quadrants-grid
# .json) and in midori. The solid-colour probe above cannot see a face
# mirrored within itself; this one can — and did: the two Z faces were
# mirrored in s and the Bridge2 background in `webgl_materials_envmaps` showed
# its seams and its church on the wrong side until they were turned.
QUADRANT_VIEWS = ("px", "nx", "pz", "nz", "py", "ny")
QUADRANT_MIN = 48  # of 54; the rest are quadrant boundaries, where a hue rounds next door

DIRECTIONS = ("px", "nx", "pz", "nz")
ROWS = {"centre": 32, "upper": 8, "lower": 56}

# three.js r185, read on this host from the live page (CubeTextureLoader /
# TextureLoader over the same files, 64x64, NoToneMapping, sRGB output).
THREE_JS = {
    ("cube", "px"): {"centre": [17, 109, 17], "upper": [40, 230, 40], "lower": [10, 57, 10]},
    ("cube", "nx"): {"centre": [109, 17, 17], "upper": [230, 40, 40], "lower": [57, 10, 10]},
    ("cube", "pz"): {"centre": [109, 17, 109], "upper": [230, 40, 230], "lower": [57, 10, 57]},
    ("cube", "nz"): {"centre": [17, 104, 109], "upper": [40, 220, 230], "lower": [10, 55, 57]},
    ("equirect", "px"): {"centre": [8, 17, 104], "upper": [20, 40, 220], "lower": [5, 10, 55]},
    ("equirect", "nx"): {"centre": [104, 104, 8], "upper": [220, 220, 20], "lower": [55, 55, 5]},
    ("equirect", "pz"): {"centre": [104, 8, 104], "upper": [220, 20, 220], "lower": [55, 5, 55]},
    ("equirect", "nz"): {"centre": [8, 104, 8], "upper": [20, 220, 20], "lower": [5, 55, 5]},
}
# midori's committed readings (the horizon blend differs; see the module doc).
MIDORI = {
    ("cube", "px"): {"centre": [13, 81, 13], "upper": [40, 230, 40], "lower": [10, 57, 10]},
    ("cube", "nx"): {"centre": [81, 13, 13], "upper": [230, 40, 40], "lower": [57, 10, 10]},
    ("cube", "pz"): {"centre": [81, 13, 81], "upper": [230, 40, 230], "lower": [57, 10, 57]},
    ("cube", "nz"): {"centre": [13, 77, 81], "upper": [40, 220, 230], "lower": [10, 55, 57]},
    ("equirect", "px"): {"centre": [6, 13, 77], "upper": [20, 40, 220], "lower": [5, 10, 55]},
    ("equirect", "nx"): {"centre": [77, 77, 6], "upper": [220, 220, 20], "lower": [55, 55, 5]},
    ("equirect", "pz"): {"centre": [77, 6, 77], "upper": [220, 20, 220], "lower": [55, 5, 55]},
    ("equirect", "nz"): {"centre": [6, 77, 6], "upper": [20, 220, 20], "lower": [5, 55, 5]},
}
# The horizon pixel's blend is a half-texel convention; this is the most it
# has been measured to differ by (28 levels on the 40..230 boundary).
CENTRE_TOLERANCE = 40


def readings(png: Path) -> dict[str, list[int]]:
    grey = np.array(Image.open(png).convert("RGB")).astype(int)
    return {name: [int(v) for v in grey[row, 32]] for name, row in ROWS.items()}


def render(scene: Path, out: Path, timeout: int) -> None:
    env = dict(os.environ)
    env.pop("DISPLAY", None)
    result = subprocess.run(
        [str(BINARY), "render", str(scene), "--out", str(out), "--at", "0", "--timeout", str(timeout)],
        capture_output=True, text=True, env=env,
    )
    if result.returncode != 0 or not out.is_file():
        raise RuntimeError(f"{scene.name}: exit {result.returncode}: {result.stderr.strip()[-400:]}")


def hue_index(pixel) -> int:
    r, g, b = (int(v) / 255 for v in pixel)
    top, bottom = max(r, g, b), min(r, g, b)
    if top == bottom:
        return -1
    if top == r:
        h = ((g - b) / (top - bottom)) % 6
    elif top == g:
        h = (b - r) / (top - bottom) + 2
    else:
        h = (r - g) / (top - bottom) + 4
    return round((h / 6 + 1) % 1 * 24) % 24


def quadrant_grid(png: Path) -> list[list[int]]:
    image = np.array(Image.open(png).convert("RGB"))
    return [[hue_index(image[y, x]) for x in (52, 128, 204)] for y in (52, 128, 204)]


def check_quadrants(render_fn, failures: list[str]) -> None:
    three = json.loads((PROBE / "reference/three-quadrants-grid.json").read_text(encoding="utf-8"))
    agree = 0
    for view in QUADRANT_VIEWS:
        out = Path(f"/tmp/skybox-quadrants-{view}.png")
        render_fn(PROBE / f"quadrants-{view}.toml", out, 300)
        mine = quadrant_grid(out)
        agree += sum(1 for r in range(3) for c in range(3) if mine[r][c] == three[view][r][c])
    print(f"skybox-probe: asymmetric cube, {agree} of 54 grid points read three.js's quadrant")
    if agree < QUADRANT_MIN:
        failures.append(f"the asymmetric cube reads {agree} of 54 quadrants like three.js (at least {QUADRANT_MIN}): a face is turned within itself")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--timeout", type=int, default=300)
    args = parser.parse_args(argv)
    if args.selftest:
        return selftest()
    if not BINARY.is_file():
        print(f"skybox-probe: {BINARY} is not built on this host — set MIDORI_BIN to the midori binary", file=sys.stderr)
        return EXIT_UNUSABLE
    failures: list[str] = []
    for kind in ("cube", "equirect"):
        for name in DIRECTIONS:
            key = (kind, name)
            scene = PROBE / f"{kind}-{name}.toml"
            out = Path(f"/tmp/skybox-probe-{kind}-{name}.png")
            try:
                render(scene, out, args.timeout)
            except RuntimeError as error:
                failures.append(str(error))
                continue
            got = readings(out)
            for pixel in ("upper", "lower"):
                diff = max(abs(a - b) for a, b in zip(got[pixel], THREE_JS[key][pixel]))
                if diff > 1:
                    failures.append(f"{kind} {name} {pixel}: {got[pixel]} against three.js {THREE_JS[key][pixel]} — the face or its orientation is wrong")
            diff = max(abs(a - b) for a, b in zip(got["centre"], THREE_JS[key]["centre"]))
            if diff > CENTRE_TOLERANCE:
                failures.append(f"{kind} {name} centre: {got['centre']} against three.js {THREE_JS[key]['centre']} — beyond the horizon blend")
            print(f"skybox-probe: {kind} {name}: upper {got['upper']} lower {got['lower']} (three.js {THREE_JS[key]['upper']} {THREE_JS[key]['lower']}); "
                  f"centre {got['centre']} vs {THREE_JS[key]['centre']} (the horizon blend)")
    check_quadrants(render, failures)
    for failure in failures:
        print(f"✗ {failure}")
    if failures:
        return EXIT_FAILED
    print(f"skybox-probe: 8 views, upper and lower pixels equal three.js's within 1 in all of them")
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(cond: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not cond:
            print(f"✗ skybox-probe selftest: {what}")
            raise SystemExit(EXIT_FAILED)

    # The committed frames read the recorded numbers.
    for key, measured in MIDORI.items():
        kind, name = key
        png = PROBE / f"reference/midori-{kind}-{name}.png"
        expect(png.is_file(), f"the {kind} {name} frame is committed")
        if png.is_file():
            got = readings(png)
            for pixel in ("upper", "lower"):
                expect(got[pixel] == measured[pixel], f"{kind} {name} {pixel} reads {got[pixel]} and the tool says {measured[pixel]}")
                expect(got[pixel] == THREE_JS[key][pixel], f"{kind} {name} {pixel} equals three.js's {THREE_JS[key][pixel]}")
            expect(max(abs(a - b) for a, b in zip(got["centre"], THREE_JS[key]["centre"])) <= CENTRE_TOLERANCE,
                   f"{kind} {name} centre is within the horizon blend")
    # The recipe: three.js's mapping verbatim in the shader, the mirror in the
    # resample, the sphere that carries it, and no Bevy Skybox.
    wesl = (ROOT / "packages/midori-model/basic.wesl").read_text(encoding="utf-8")
    expect("atan2(dir.z, dir.x) / (2.0 * PI) + 0.5" in wesl, "the sky's u is three.js's equirectUv")
    expect("asin(clamp(dir.y, -1.0, 1.0)) / PI + 0.5" in wesl, "and its v")
    expect("vec2<f32>(sky_uv.x, 1.0 - sky_uv.y)" in wesl, "with Bevy's top-left uv origin (three.js's texture is flipY'd)")
    expect("normalize(vertex.world_position.xyz - view.world_position)" in wesl, "the direction is fragment - camera")
    expect("material.mode == 4u" in wesl and "pub const SKYBOX: u32 = 4;" in (ROOT / "packages/midori-model/src/basic.rs").read_text(encoding="utf-8"),
           "the sky is the fourth mode")
    engine = (ROOT / "packages/midori-engine/src/skybox.rs").read_text(encoding="utf-8")
    expect("midori_plugin::{SceneImage, faces_to_equirect}" in engine or "faces_to_equirect" in engine,
           "the skybox resamples through the contract crate's faces_to_equirect (one function for the sky and the environment)")
    plugin = (ROOT / "packages/midori-plugin/src/lib.rs").read_text(encoding="utf-8")
    expect("let (x, y, z) = (-x, y, z);" in plugin, "the resample mirrors a file cube in x as WebGLBackground does")
    expect("SkyboxRequest" in engine and "bevy::core_pipeline::Skybox" not in engine, "the engine hands over an equirect image, not Bevy's Skybox node")
    sky = (ROOT / "packages/midori-model/src/sky.rs").read_text(encoding="utf-8")
    expect("NotShadowCaster" in sky, "the sky sphere casts no shadow")
    expect("BasicMaterial::skybox(" in sky, "and wears the sky material")
    expect("camera.translation()" in sky, "and follows the camera")
    three_q = json.loads((PROBE / "reference/three-quadrants-grid.json").read_text(encoding="utf-8"))
    agree = 0
    for view in QUADRANT_VIEWS:
        png = PROBE / f"reference/midori-quadrants-{view}.png"
        expect(png.is_file(), f"the asymmetric cube's {view} frame is committed")
        if png.is_file():
            mine = quadrant_grid(png)
            agree += sum(1 for r in range(3) for c in range(3) if mine[r][c] == three_q[view][r][c])
    expect(agree >= QUADRANT_MIN, f"the committed asymmetric-cube frames read {agree} of 54 quadrants like three.js")
    squashed = " ".join(plugin.split())
    expect("if z > 0.0 { (4, x / z.abs(), -y / z.abs()) } else { (5, -x / z.abs(), -y / z.abs()) }" in squashed,
           "the two Z faces are read mirrored in s (the asymmetric cube found it); the other four by the GL convention")
    expect("if x > 0.0 { (0usize, -z / x.abs(), -y / x.abs()) } else { (1, z / x.abs(), -y / x.abs()) }" in squashed, "+X and −X by the GL convention")
    # A negative control: a frame with the faces the wrong way round fails.
    wrong = dict(MIDORI[("cube", "px")])
    wrong["upper"] = [230, 40, 40]
    expect(wrong["upper"] != THREE_JS[("cube", "px")]["upper"], "the +x upper pixel tells the mirrored cube from the unmirrored one")
    print(f"skybox-probe selftest: {checks} assertions passed")
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
