#!/usr/bin/env python3
"""offscreen_probe.py — does a `[[cameras]]` entry draw its own view, and does
`render --target <id>` read it back?

`scenes/threejs/offscreen-probe` holds two unlit, vertex-coloured cubes: a
red one at (-1.5, 2.5) that only the MAIN camera looks at, and a blue one at
(1.5, 0) that the offscreen camera `side` looks straight down at from x = 3.
The document's `[[cameras]]` entry gives `side` its own 240x160 image.

Three claims, each a render:
  * the main camera's still is 320x240 and shows the red cube and nothing blue;
  * `render --target side` writes a 240x160 still — the entry's own size —
    showing the blue cube and nothing red;
  * `screen.toml` puts a textured quad (`model.gltf` with `image = "side"`)
    in front of the cubes, and the quad's centre shows the side view's blue —
    the "screen" that displays what an offscreen camera sees;
  * `chain.toml` is the two-pass composer: an offscreen `source` camera at
    the main camera's stance -> screen A under DotScreen -> a `stage` camera
    looking at A -> screen B under RGBShift -> the main camera. Two passes
    chained, each reading the one before;
  * `shift.toml` and `dot.toml` run three.js's `RGBShiftShader` and
    `DotScreenShader` over that view (`post = "rgb_shift"` / `"dot_screen"`):
    the shift keeps the cube blue inside (a flat colour samples the same at
    every offset) and the halftone turns the view into a dot screen of many
    grey levels. The post chain of the examples, on the same screen.

The second claim is the capability: before round 266 a scene had exactly one
camera and no way to name a second view. The size check catches a `--target`
that silently fell back to the main camera; the colour checks catch the two
views stacking into one image (which is what the first implementation did).

    python3 tools/offscreen_probe.py
    python3 tools/offscreen_probe.py --selftest  # reads the committed PNGs only

Exit codes: 0 both claims hold / 1 a claim failed or a render failed / 2 the
arguments or prerequisites could not be used.
"""
from __future__ import annotations

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
from PIL import Image

import still

ROOT = Path(__file__).resolve().parent.parent
PROBE = ROOT / "scenes/threejs/offscreen-probe"
SCENE = PROBE / "scene.toml"

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

MEASURED = {
    "main": {"size": (320, 240), "red": 10150, "blue": 0},
    "side": {"size": (240, 160), "red": 0, "blue": 27402},
    "screen": {"size": (320, 240), "centre_blue": 19200},
    # The two three.js ShaderPasses over the side view: the shift leaves the
    # blue cube blue (its R and B sample the same flat colour inside it) and
    # the halftone turns the view into a dot screen of many grey levels.
    "shift": {"size": (320, 240), "centre_blue": 17470, "grey_levels": 86},
    "dot": {"size": (320, 240), "grey_levels": 238},
    # The two-pass chain: source -> DotScreen (screen A) -> the stage camera
    # looks at A -> RGBShift (screen B) -> the main camera. The shift's
    # channel split leaves red-only and blue-only pixels where one pass alone
    # left a flat colour.
    # The chain's numbers are a RANGE, not a point: two offscreen cameras and
    # two screens read each other within one frame, and on llvmpipe the
    # sampling order is not fixed — three runs read 954 / 1195 / 1843 blue.
    # The claim is that both passes ran, not how many pixels each caught.
    "chain": {"size": (320, 240), "centre_blue_min": 800, "grey_levels_min": 40},
}


def red(frame: np.ndarray) -> int:
    return int(((frame[..., 0] > frame[..., 2] + 60) & (frame[..., 0] > 80)).sum())


def blue(frame: np.ndarray) -> int:
    return int(((frame[..., 2] > frame[..., 0] + 60) & (frame[..., 2] > 80)).sum())


def facts(frame: np.ndarray) -> dict:
    h, w = frame.shape[:2]
    centre = frame[60:180, 80:240]
    grey = centre.mean(axis=2)
    return {
        "size": (w, h),
        "red": red(frame),
        "blue": blue(frame),
        "centre_blue": blue(centre),
        "grey_levels": int(len(np.unique(grey.round()))),
    }


def judge(view: str, f: dict) -> list[str]:
    want = MEASURED[view]
    failures = []
    if f["size"] != want["size"]:
        failures.append(f"{view}: the still is {f['size'][0]}x{f['size'][1]}, not {want['size'][0]}x{want['size'][1]}")
    if view == "main":
        if f["blue"] != 0:
            failures.append(f"main: the main camera's still shows {f['blue']} blue pixels — the side view leaked in")
        if f["red"] < 9000:
            failures.append(f"main: only {f['red']} red pixels (measured {want['red']})")
    elif view == "side":
        if f["red"] != 0:
            failures.append(f"side: the offscreen still shows {f['red']} red pixels — the main view stacked into it")
        if f["blue"] < 25000:
            failures.append(f"side: only {f['blue']} blue pixels (measured {want['blue']})")
    elif view == "shift":
        # RGBShift over the side view: the cube stays blue inside (flat colour
        # samples the same at every offset), so the centre is still blue —
        # and the pass ran, which the plain screen's count alone cannot say.
        if f["centre_blue"] < 15000:
            failures.append(f"shift: the pass lost the view — only {f['centre_blue']} blue pixels at the centre")
    elif view == "chain":
        # Screen B shows the stage view under RGBShift: blue-dominant (the
        # cube) and many grey levels (the shift's split) — both passes ran.
        want = MEASURED["chain"]
        if f["centre_blue"] < want["centre_blue_min"] or f["grey_levels"] < want["grey_levels_min"]:
            failures.append(f"chain: blue {f['centre_blue']} / grey levels {f['grey_levels']} — the two-pass chain did not run end to end")
    elif view == "dot":
        # DotScreen: a halftone — many grey levels where the plain screen had one flat colour.
        if f["grey_levels"] < 150:
            failures.append(f"dot: only {f['grey_levels']} grey levels at the centre (measured 238) — the halftone did not run")
    else:
        # The screen: a quad carrying the offscreen image. Its centre must be
        # the side view's blue — the cubes behind it are at the centre too,
        # but the quad at z = 2 covers them, so the centre is the IMAGE.
        if f["centre_blue"] < 18000:
            failures.append(f"screen: only {f['centre_blue']} blue pixels at the centre (measured {want['centre_blue']}) — the quad is not showing the offscreen image")
    return failures


def render(target: str | None, scene: Path = SCENE) -> np.ndarray:
    with tempfile.TemporaryDirectory(prefix="offscreen-probe-") as scratch:
        png = Path(scratch) / "view.png"
        command = still.render_command([], scene, png, 0, 180, headless=True, at=0.0)
        if target:
            command += ["--target", target]
        run = subprocess.run(command, cwd=ROOT, check=False, timeout=300, capture_output=True)
        if run.returncode != 0 or not png.is_file():
            raise RuntimeError(f"the render ({target or 'main'}) exited with {run.returncode} and wrote no frame")
        return np.array(Image.open(png).convert("RGB")).astype(int)


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            print(f"✗ offscreen-probe selftest: {what}")
            raise SystemExit(EXIT_FAILED)

    def read(name: str) -> dict:
        return facts(np.array(Image.open(PROBE / name).convert("RGB")).astype(int))

    main, side, screen = read("main.png"), read("side.png"), read("screen.png")
    shift, dot = read("shift.png"), read("dot.png")
    chain = read("chain.png")
    for view, f in (("main", main), ("side", side), ("screen", screen), ("shift", shift), ("dot", dot)):
        want = MEASURED[view]
        got = {k: f[k] for k in want}
        expect(got == want, f"the committed {view} frame reads {got}, the tool says {want}")
        expect(judge(view, f) == [], f"the committed {view} frame passes: {judge(view, f)}")
    # The chain's claim is a range (see MEASURED): the committed frame must sit in it.
    expect(judge("chain", chain) == [], f"the committed chain frame passes: {judge('chain', chain)}")
    # Negative controls: each must fail the claim it is meant to catch.
    expect(judge("side", {**side, "size": (320, 240)}) != [], "a --target that fell back to the main size fails")
    expect(judge("side", {**side, "red": 500}) != [], "a stacked side view (red in it) fails")
    expect(judge("main", {**main, "blue": 500}) != [], "a main view with the side leaking in fails")
    expect(judge("screen", {**screen, "centre_blue": 0}) != [], "a screen whose quad shows nothing fails")
    expect(judge("dot", {**dot, "grey_levels": 3}) != [], "a halftone that is really a flat screen fails")
    expect(judge("chain", {**chain, "centre_blue": 0, "grey_levels": 3}) != [], "a chain whose screen B shows nothing fails")
    print(f"offscreen-probe selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    m, s, sc = facts(render(None)), facts(render("side")), facts(render(None, PROBE / "screen.toml"))
    sh, dt = facts(render(None, PROBE / "shift.toml")), facts(render(None, PROBE / "dot.toml"))
    ch = facts(render(None, PROBE / "chain.toml"))
    failures = [*judge("main", m), *judge("side", s), *judge("screen", sc), *judge("shift", sh), *judge("dot", dt), *judge("chain", ch)]
    print(f"offscreen probe: main {m['size'][0]}x{m['size'][1]} red {m['red']} blue {m['blue']} | "
          f"side {s['size'][0]}x{s['size'][1]} red {s['red']} blue {s['blue']} | screen centre blue {sc['centre_blue']} | "
          f"shift centre blue {sh['centre_blue']} | dot grey levels {dt['grey_levels']} | chain blue {ch['centre_blue']} levels {ch['grey_levels']}")
    if failures:
        for f in failures:
            print(f"✗ {f}", file=sys.stderr)
        return EXIT_FAILED
    print("offscreen probe: two cameras, two views, each read back on its own, and a screen showing the side view — as measured")
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
