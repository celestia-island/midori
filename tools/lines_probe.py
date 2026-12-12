#!/usr/bin/env python3
"""Do three.js lines and points draw in midori, and where?

`scenes/threejs/probe-lines` holds a three.js `Line` (a triangle outline,
glTF mode 3 LINE_STRIP) and three `Points` (mode 0), exported by
GLTFExporter with `KHR_materials_unlit` on both materials — three.js's
`LineBasicMaterial` and `PointsMaterial` are unlit. midori loads the GLB as one
`model.gltf native` node.

What this tool measures, against the committed three.js frame of the same
line:

* **the path**: every three.js line pixel must lie within one pixel (8-
  neighbourhood) of a midori pixel, and the two outlines' bounding boxes must
  agree within one pixel on each side. That is "the line is where three.js
  draws it".
* **the width** is reported, not bounded: three.js draws a 1-pixel line at
  255; midori's line, on this machine, is 1.4 pixels of coverage (two
  brightness levels per segment, 0.88 and 0.54) — llvmpipe's Vulkan lines are
  smooth and sqrt(2) wide. That is the software rasteriser's property, not
  midori's; a GPU draws 1-pixel aliased lines. So the tool prints the ratio
  and asserts nothing about it.
* **points** draw as single pixels (four here); three.js `PointsMaterial.size`
  has no glTF spelling, so three.js's 8-pixel sprites are a recorded gap.

`--selftest` reads the two committed PNGs and checks the same path facts,
plus three negative controls: a line shifted by two pixels must fail the
containment, an eroded outline must fail the bounding box, and an empty frame
must fail everything.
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
SCENE = ROOT / "scenes/threejs/probe-lines/probe.toml"
THREE_LINE = ROOT / "scenes/threejs/probe-lines/reference/three-line-64x64.png"
MIDORI_FRAME = ROOT / "scenes/threejs/probe-lines/reference/midori-lines-points-64x64.png"

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

MEASURED = {"three_px": 36, "three_bbox": [23, 40, 23, 41], "midori_bbox": [22, 41, 23, 41], "midori_px": 73}  # at the >100 outline threshold


def outline(grey: np.ndarray, threshold: int = 100) -> np.ndarray:
    return grey > threshold


def bbox(mask: np.ndarray) -> tuple[int, int, int, int] | None:
    ys, xs = np.nonzero(mask)
    if len(xs) == 0:
        return None
    return int(xs.min()), int(xs.max()), int(ys.min()), int(ys.max())


def dilate(mask: np.ndarray) -> np.ndarray:
    """One pixel in every direction, numpy-only (no scipy here)."""
    out = mask.copy()
    for dy in (-1, 0, 1):
        for dx in (-1, 0, 1):
            if dy == 0 and dx == 0:
                continue
            shifted = np.zeros_like(mask)
            h, w = mask.shape
            ys_src = slice(max(0, -dy), min(h, h - dy))
            xs_src = slice(max(0, -dx), min(w, w - dx))
            ys_dst = slice(max(0, dy), min(h, h + dy))
            xs_dst = slice(max(0, dx), min(w, w + dx))
            shifted[ys_dst, xs_dst] = mask[ys_src, xs_src]
            out |= shifted
    return out


def path_facts(three: np.ndarray, midori: np.ndarray) -> dict:
    t, m = outline(three), outline(midori)
    tb, mb = bbox(t), bbox(m)
    contained = float((t & dilate(m)).sum() / t.sum()) if t.any() else 0.0
    return {
        "three_px": int(t.sum()), "midori_px": int(m.sum()),
        "three_bbox": tb, "midori_bbox": mb,
        "contained": contained,
        "width_ratio": round(float(m.sum()) / max(1, t.sum()), 3),
    }


def judge(facts: dict) -> list[str]:
    failures = []
    tb, mb = facts["three_bbox"], facts["midori_bbox"]
    if tb is None or mb is None:
        failures.append(f"one side drew no line: three.js bbox {tb}, midori bbox {mb}")
        return failures
    if any(abs(a - b) > 1 for a, b in zip(tb, mb)):
        failures.append(f"the outline is elsewhere: three.js bbox {tb}, midori bbox {mb}")
    if facts["contained"] < 0.97:
        failures.append(f"only {facts['contained']:.3f} of three.js's line pixels lie within one pixel of midori's")
    return failures


def render_midori() -> np.ndarray:
    with tempfile.TemporaryDirectory(prefix="lines-probe-") as scratch:
        png = Path(scratch) / "lines.png"
        command = still.render_command([], SCENE, png, 0, 180, headless=True, at=0.0)
        run = subprocess.run(command, cwd=ROOT, check=False, timeout=300, capture_output=True)
        if run.returncode != 0 or not png.is_file():
            raise RuntimeError(f"the render exited with {run.returncode} and wrote no frame")
        return np.array(Image.open(png).convert("L")).astype(int)


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            print(f"✗ lines-probe selftest: {what}")
            raise SystemExit(EXIT_FAILED)

    for frame in (THREE_LINE, MIDORI_FRAME):
        expect(frame.is_file(), f"{frame.name} is committed")
    three = np.array(Image.open(THREE_LINE).convert("L")).astype(int)
    midori = np.array(Image.open(MIDORI_FRAME).convert("L")).astype(int)
    facts = path_facts(three, midori)
    expect(facts["three_px"] == MEASURED["three_px"], f"the committed three.js line reads {facts['three_px']} px, the tool says {MEASURED['three_px']}")
    expect(list(facts["three_bbox"]) == MEASURED["three_bbox"], f"three.js bbox {facts['three_bbox']} vs {MEASURED['three_bbox']}")
    expect(list(facts["midori_bbox"]) == MEASURED["midori_bbox"], f"midori bbox {facts['midori_bbox']} vs {MEASURED['midori_bbox']}")
    expect(facts["midori_px"] == MEASURED["midori_px"], f"the committed midori line reads {facts['midori_px']} px, the tool says {MEASURED['midori_px']}")
    expect(judge(facts) == [], f"the committed pair passes its own judgement: {judge(facts)}")
    expect(facts["width_ratio"] > 1.2, "midori's line is wider than three.js's on this rasteriser (llvmpipe's smooth lines) — reported, not bounded")
    # Negative controls: each must fail the judgement it is meant to catch.
    t = outline(three)
    shifted = np.roll(t, 2, axis=1)
    expect(judge(path_facts(three, shifted * 255)) != [], "a line shifted two pixels fails")
    shrunk = np.zeros_like(t)
    shrunk[26:39, 26:38] = t[26:39, 26:38]
    expect(judge(path_facts(three, shrunk * 255)) != [], "an outline clipped at its corners fails the bounding box")
    expect(judge(path_facts(three, np.zeros_like(three))) != [], "an empty frame fails")
    expect(dilate(np.zeros_like(t)).sum() == 0, "dilating nothing gives nothing")
    print(f"lines-probe selftest: {checks} assertions passed")
    return EXIT_OK


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true", help="check the committed frames and the tool's own judgements")
    args = parser.parse_args(argv)
    if args.selftest:
        return selftest()
    if not THREE_LINE.is_file():
        print("lines-probe: the three.js reference frame is not committed", file=sys.stderr)
        return EXIT_UNUSABLE
    try:
        midori = render_midori()
    except RuntimeError as error:
        print(f"lines-probe: {error}", file=sys.stderr)
        return EXIT_FAILED
    three = np.array(Image.open(THREE_LINE).convert("L")).astype(int)
    facts = path_facts(three, midori)
    print(f"lines-probe: three.js {facts['three_px']} px bbox {facts['three_bbox']}; midori {facts['midori_px']} px bbox "
          f"{facts['midori_bbox']}; within one pixel: {facts['contained']:.3f}; width ratio {facts['width_ratio']} "
          "(llvmpipe draws smooth sqrt(2)-wide lines; reported, not bounded)")
    failures = judge(facts)
    for line in failures:
        print(f"✗ {line}")
    return EXIT_FAILED if failures else EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
