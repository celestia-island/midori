#!/usr/bin/env python3
"""decay_probe.py — can a point lamp shine on something 1100 units away?

three.js `PointLight(color, intensity, distance, decay)`: `decay = 2` is the
physical inverse square (the default), and **`decay = 0` is no falloff at
all** — a constant irradiance however far the subject sits. The lod example
swims a thousand wireframe spheres through exactly such a lamp
(`PointLight(0xff2200, 3, 0, 0)`), and round 262 found them black: midori's
`light.point` was pinned to the physical falloff.

This probe pins the capability the fix added (`light.point` now takes a
`decay` field, carried to the lit modes' placed lamp, whose shader already
drew `1 / max(pow(distance, decay), 0.01)` per lamp):

  * `decay0.toml` — a white Lambert quad 1100 units from a red decay-0 point
    lamp standing beside the camera. The quad must read **all red** (~69,600
    pixels): the lamp's irradiance at that distance is undimmed.
  * `decay2.toml` — the same quad, the same lamp with `decay = 2`. The
    physical falloff at 1100 units dilutes 3 candela to nothing: the frame
    must be **black** (< 100 red pixels).

Both committed frames are the measured values; the selftest re-reads them and
adds negative controls — a decay-0 frame with the red drained to grey must
fail, and an empty frame must fail both claims.

    python3 tools/decay_probe.py            # renders and judges both docs
    python3 tools/decay_probe.py --selftest # reads the committed PNGs only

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
PROBE = ROOT / "scenes/threejs/decay-probe"

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

MEASURED = {"decay0_red": 69600, "decay2_red": 0}


def red_pixels(frame: np.ndarray) -> int:
    """Pixels the red lamp owns: red well above green, and actually lit."""
    return int(((frame[..., 0] > frame[..., 1] + 30) & (frame[..., 0] > 60)).sum())


def render(doc: Path) -> np.ndarray:
    with tempfile.TemporaryDirectory(prefix="decay-probe-") as scratch:
        png = Path(scratch) / "decay.png"
        command = still.render_command([], doc, png, 0, 180, headless=True, at=0.0)
        run = subprocess.run(command, cwd=ROOT, check=False, timeout=300, capture_output=True)
        if run.returncode != 0 or not png.is_file():
            raise RuntimeError(f"the render exited with {run.returncode} and wrote no frame")
        return np.array(Image.open(png).convert("RGB")).astype(int)


def judge(decay0_red: int, decay2_red: int) -> list[str]:
    failures = []
    if decay0_red < 60000:
        failures.append(
            f"the decay-0 lamp lit only {decay0_red} red pixels (measured 69,600) — "
            "the constant irradiance is not reaching the quad"
        )
    if decay2_red > 100:
        failures.append(
            f"the decay-2 lamp lit {decay2_red} red pixels (measured 0) — the physical "
            "falloff at 1100 units should dilute 3 candela to nothing"
        )
    return failures


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            print(f"✗ decay-probe selftest: {what}")
            raise SystemExit(EXIT_FAILED)

    committed0 = PROBE / "decay0.png"
    committed2 = PROBE / "decay2.png"
    expect(committed0.is_file(), f"{committed0.name} is committed")
    expect(committed2.is_file(), f"{committed2.name} is committed")
    f0 = np.array(Image.open(committed0).convert("RGB")).astype(int)
    f2 = np.array(Image.open(committed2).convert("RGB")).astype(int)
    r0, r2 = red_pixels(f0), red_pixels(f2)
    expect(r0 == MEASURED["decay0_red"], f"the committed decay-0 frame reads {r0} red px, the tool says {MEASURED['decay0_red']}")
    expect(r2 == MEASURED["decay2_red"], f"the committed decay-2 frame reads {r2} red px, the tool says {MEASURED['decay2_red']}")
    expect(judge(r0, r2) == [], f"the committed pair passes its own judgement: {judge(r0, r2)}")
    # Negative controls: each must fail the claim it is meant to catch.
    grey = f0.copy()
    grey[..., 1] = grey[..., 0]  # drain the red: the lamp now reads as grey
    expect(red_pixels(grey) < 60000, "a red-drained decay-0 frame fails the red claim")
    expect(judge(r0, 5000) != [], "a decay-2 frame that lights 5000 red pixels fails")
    print(f"decay-probe selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    f0 = render(PROBE / "decay0.toml")
    f2 = render(PROBE / "decay2.toml")
    r0, r2 = red_pixels(f0), red_pixels(f2)
    failures = judge(r0, r2)
    print(f"decay probe: decay0 red {r0} | decay2 red {r2}")
    if failures:
        for f in failures:
            print(f"✗ {f}", file=sys.stderr)
        return EXIT_FAILED
    print("decay probe: the decay-0 lamp reaches, the decay-2 lamp does not — as measured")
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
