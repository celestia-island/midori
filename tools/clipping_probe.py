#!/usr/bin/env python3
"""The clipping-plane probe: `clip = { normal, distance }` against three.js
`clippingPlanes`.

three.js's clipping planes discard every fragment on a plane's negative side
(`Plane.distanceToPoint < 0`), before anything is shaded — three.js's
`clipping_planes_fragment`. midori carries the same shape on every basic-mode
material: the document names one plane per model node
(`[nodes.config.clip] normal = [x, y, z] distance = d`), `basic.wesl` reads it
as a `vec4` and discards in the same place, and the lit modes, the mirror
mode and the unlit shortcut all fold it in.

What must agree is the CUT and the shading of what remains: a Phong sphere cut
by the plane normal (0, -1, 0) at 0.5 reads three.js's pixels outright
(MAD 0.0847 at the committed frame, the centre (97, 183, 9) on both).

What is NOT proven here, and recorded on the board that uses it with shadows:
whether the cut also clips the SHADOW (three.js's `clipShadows: true`). Bevy
renders opaque materials into the shadow map with a depth-only pipeline, so
the discard does not run there; a clipped object's shadow is the unclipped
object's. `alphaToCoverage` is another gap (it needs MSAA).

Round 64 added up to four planes combined by three.js `clipIntersection`:
`planes = [[[nx, ny, nz], constant], ...]`, `intersection = true|false`. BOTH
combine rules are probed to three.js's own frames: the intersection cut reads
MAD 0.0904, the union cut MAD 0.0165, a two-plane union 0.0282, a y+z pair
0.0237 — and the single plane 0.0855 (all at the committed frames).

Round 65's correction, worth remembering: an earlier revision recorded the
union rule as OPEN ("three.js keeps a 2660-px crescent where midori keeps 55
px"). The crescent was the probe asset's fault, not the shader's — the
committed sphere.glb was exported WITHOUT `side: DoubleSide`, so midori (which
honours the GLB) never drew the back-face the union rule leaves visible,
while three.js's probe material carried `side: DoubleSide`. Re-exporting the
sphere double-sided matched every rule outright. The rule stood on one leg
because its asset stood on another.

Usage: `--timeout N` renders the probe scene and compares; `--selftest` reads
the committed frames and the recipe. Exit 0 only when the cut agrees.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
PROBE = ROOT / "scenes/threejs/clipping-probe"
# The binary this probe drives, from the development host's build tree — a
# clone has no such file. MIDORI_BIN points the probe at another build.
BINARY = Path(os.environ.get("MIDORI_BIN", "/mnt/work/target-midori/debug/midori"))

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

# Where the cut must show, read from three.js's committed frame — as (x, y),
# which is how the reader below indexes: the centre of the surviving bowl, the
# cut face itself (background above the cut), the shaded rim under it, and the
# Fresnel band on the light side — where three.js's specular and midori's
# could differ first, so it is a named point rather than a silent one.
POINTS = {
    "centre": (128, 128),
    "above_the_cut": (128, 52),
    "rim_below": (128, 172),
    "fresnel_band": (172, 128),
}
THREE_JS = {
    "centre": [97, 183, 9],
    "above_the_cut": [0, 0, 0],
    "rim_below": [69, 134, 5],
    "fresnel_band": [110, 207, 12],
}
MIDORI = {
    "centre": [97, 183, 9],
    "above_the_cut": [0, 0, 0],
    "rim_below": [69, 134, 5],
    "fresnel_band": [110, 207, 12],
}
MAX_MEAN_DIFFERENCE = 1.0
MIN_CORRELATION = 0.99


def render(scene: Path, out: Path, timeout: int) -> None:
    env = dict(os.environ)
    env.pop("DISPLAY", None)
    result = subprocess.run(
        [str(BINARY), "render", str(scene), "--out", str(out), "--at", "0", "--timeout", str(timeout)],
        capture_output=True, text=True, env=env,
    )
    if result.returncode != 0 or not out.is_file():
        raise RuntimeError(f"{scene.name}: exit {result.returncode}: {result.stderr.strip()[-400:]}")


def agreement(a: Image.Image, b: Image.Image) -> tuple[float, float]:
    x = np.array(a).astype(float)
    y = np.array(b).astype(float)
    mad = float(np.abs(x - y).mean())
    weakest = 1.0
    for c in range(3):
        xc, yc = x[:, :, c].ravel(), y[:, :, c].ravel()
        if xc.std() > 1e-6 and yc.std() > 1e-6:
            weakest = min(weakest, float(np.corrcoef(xc, yc)[0, 1]))
    return mad, weakest


def check_frame(midori_png: Path) -> list[str]:
    failures: list[str] = []
    ours = np.array(Image.open(midori_png).convert("RGB")).astype(int)
    ref = np.array(Image.open(PROBE / "reference/three-sphere-256x256.png").convert("RGB")).astype(int)
    for what, (x, y) in POINTS.items():
        if ours[y, x].tolist() != THREE_JS[what]:
            failures.append(f"{what}: midori reads {ours[y, x].tolist()}, three.js {THREE_JS[what]}")
    mad, corr = agreement(Image.open(PROBE / "reference/three-sphere-256x256.png"), Image.open(midori_png))
    if corr < MIN_CORRELATION or mad > MAX_MEAN_DIFFERENCE:
        failures.append(
            f"the frame reads MAD {mad:.3f} (at most {MAX_MEAN_DIFFERENCE}) / correlation {corr:.4f} "
            f"(at least {MIN_CORRELATION}) — the cut or its shading has moved"
        )
    print(f"clipping-probe: MAD {mad:.4f} correlation {corr:.6f}; centre {ours[128, 128].tolist()} against {THREE_JS['centre']}; fresnel band {ours[128, 172].tolist()} against {THREE_JS['fresnel_band']}")
    return failures


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--timeout", type=int, default=600)
    args = parser.parse_args(argv)
    if args.selftest:
        return selftest()
    if not BINARY.is_file():
        print(f"clipping-probe: {BINARY} is not built on this host — set MIDORI_BIN to the midori binary", file=sys.stderr)
        return EXIT_UNUSABLE
    out = Path("/tmp/clipping-probe.png")
    try:
        render(PROBE / "probe.toml", out, args.timeout)
    except RuntimeError as error:
        print(f"✗ {error}")
        return EXIT_FAILED
    failures = check_frame(out)
    for failure in failures:
        print(f"✗ {failure}")
    if failures:
        return EXIT_FAILED
    print("clipping-probe: the plane cuts where three.js's plane cuts, and what survives shades the same")
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(cond: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not cond:
            print(f"✗ clipping-probe selftest: {what}")
            raise SystemExit(EXIT_FAILED)

    png = PROBE / "reference/midori-sphere-256x256.png"
    expect(png.is_file(), "the committed frame is here")
    if png.is_file():
        failures = check_frame(png)
        expect(not failures, "; ".join(failures))
        ours = np.array(Image.open(png).convert("RGB")).astype(int)
        for what, (x, y) in POINTS.items():
            expect(ours[y, x].tolist() == MIDORI[what], f"the committed {what} reads MIDORI's recorded value")
    # The intersection probe (round 64): three planes (+x, -y, -z) combined by
    # `clipIntersection = true` — midori reads three.js's frame to a level per
    # channel. The union rule is a recorded open question, NOT green: three.js
    # keeps a 2660-px crescent where midori keeps 55 px, and the difference is
    # still unexplained (the single-plane sign is proven by the committed
    # frames above; the multi-plane union is not).
    ipng = PROBE / "reference/midori-inter-256x256.png"
    expect(ipng.is_file(), "the intersection frame is committed")
    if ipng.is_file():
        iref = np.array(Image.open(PROBE / "reference/three-inter-256x256.png").convert("RGB")).astype(int)
        iours = np.array(Image.open(ipng).convert("RGB")).astype(int)
        mad = float(np.abs(iours - iref).mean())
        expect(mad < 4.0, f"the intersection cut reads three.js's frame (MAD {mad:.3f}, at most 4.0)")
        # One level off at the sampled points (the cut edges antialias): the
        # named points read three.js's pixel within 1, the frame within MAD 4.
        for (x, y) in ((128, 128), (128, 96)):
            off = max(abs(int(a) - int(b)) for a, b in zip(iours[y, x], iref[y, x]))
            expect(off <= 1, f"the intersection point ({x},{y}) reads three.js's pixel within 1 (off by {off})")
    # The union frames: three.js's y+z union keeps a large crescent (the
    # back face, which the two planes leave); a single-sided probe asset hid
    # it for a round. Committed on both sides now.
    for kind, three_name, mine_name in (
        ("inter", "three-inter-256x256", "midori-inter-256x256"),
        ("union", "three-union-256x256", "midori-union-256x256"),
        ("yz", "three-yz-union-256x256", "midori-yz-256x256"),
        ("2p", "three-2p-false-256x256", "midori-2p-256x256"),
    ):
        iref = PROBE / f"reference/{three_name}.png"
        imine = PROBE / f"reference/{mine_name}.png"
        expect(iref.is_file() and imine.is_file(), f"the {kind} frames are committed")
        if iref.is_file() and imine.is_file():
            x = np.array(Image.open(iref).convert("RGB")).astype(float)
            y = np.array(Image.open(imine).convert("RGB")).astype(float)
            mad = float(np.abs(x - y).mean())
            expect(mad < 1.0, f"the {kind} cut reads three.js's frame (MAD {mad:.4f}, at most 1.0)")
    wesl_path = ROOT / "packages/midori-model/basic.wesl"
    if wesl_path.is_file():
        wesl = wesl_path.read_text(encoding="utf-8")
        expect("dot(vertex.world_position.xyz, c.xyz) + c.w < 0.0" in wesl
               and "discard;" in wesl and "material.clip_intersection > 0.5" in wesl,
               "the fragment discards per plane before shading, combined by clip_intersection")
    basic = (ROOT / "packages/midori-model/src/basic.rs").read_text(encoding="utf-8")
    expect("pub clips: [LinearRgba; 4]," in basic and "pub clip_intersection: f32," in basic,
           "the uniform carries up to four planes and their combine rule")
    expect("pub fn with_clips(mut self, planes: Option<(&[[f32; 4]], bool)>) -> Self {" in basic,
           "the dress names the planes through a builder")
    model = (ROOT / "packages/midori-model/src/lib.rs").read_text(encoding="utf-8")
    expect("pub clip: Option<ClipSpec>," in model and "pub struct ModelClip(pub ClipSpec);" in model,
           "`clip` is a document option on a model node (one plane, or planes + intersection)")
    expect(model.count("with_clips(") == 4, "every conversion path folds the planes in")
    # A negative control in prose: the mutation that disabled the discard read
    # the cut-face point [114, 213, 13] against three.js's [0, 0, 0] (the whole
    # sphere came back) and MAD 10.657 — the committed-frame check above bites
    # exactly that. (An earlier revision of this table carried three.js's rim
    # value from a probe document that set the Phong specular by hand; the
    # committed frames and the recipe below are the record, and the values
    # here are read from them.)
    print(f"clipping-probe selftest: {checks} assertions passed")
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
