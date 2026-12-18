#!/usr/bin/env python3
"""The environment-map probe: `light.environment { image }` against three.js
`scene.environment`.

three.js prefilters an equirectangular sky with PMREM (a GGX lobe per
roughness) and samples it from every Standard material. midori resamples the
image into a cube on the CPU (256-wide faces), builds a box-filtered mip
chain, and hands that to Bevy's `EnvironmentMapLight` as both the diffuse and
the specular map — the shape its studio preset already had. 91 of the three.js
examples set a scene environment, 70 of them from an .hdr; this is what
makes them drawable at all.

What must agree is the ORIENTATION: the chrome sphere (roughness 0) reflects
the sky where three.js reflects it. The probe that settled it is
`directions.png`, a synthetic sky whose colour names the direction it comes
from (+x red, -x green, +y blue, -y yellow, +z magenta, -z cyan): on the
first attempt the sphere's centre — the +z it reflects back at the camera —
read the -z colour in midori, and the two Z faces of the cube are filled the
other way round since. What differs is the BLUR: the rough sphere (0.5) shows
the mip chain's texels where three.js's PMREM is smooth — the recorded gap,
bounded loosely and printed.

Usage: `--port 9333` renders the three probe scenes; `--selftest` reads the
committed frames and the recipe. Exit 0 only when the orientation agrees.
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
PROBE = ROOT / "scenes/threejs/envmap-probe"
# The binary this probe drives, from the development host's build tree — a
# clone has no such file. MIDORI_BIN points the probe at another build.
BINARY = Path(os.environ.get("MIDORI_BIN", "/mnt/work/target-midori/debug/midori"))

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

COLOURS = {
    "red": (255, 0, 0),
    "green": (0, 255, 0),
    "blue": (0, 0, 255),
    "yellow": (255, 255, 0),
    "magenta": (255, 0, 255),
    "cyan": (0, 255, 255),
    "black": (0, 0, 0),
}

# Where the chrome sphere (centre x=150, y=128 in 512x256) reflects a named
# direction, and what three.js shows there.
DIRECTIONS = {
    "centre (+z)": ((150, 128), "magenta"),
    "right (+x)": ((220, 128), "red"),
    "upper-right (+y/+x)": ((200, 78), "blue"),
}

# three.js's chrome-sphere centres, read live on this host.
THREE_JS = {"jpg": [6, 7, 10], "hdr": [113, 134, 158]}
MIDORI = {"jpg": [5, 6, 8], "hdr": [109, 130, 154]}
# The blur gap: the weakest channel correlation over the whole frame.
# Round 62 switched the scene environment from a raw cube to Bevy's *generated*
# one (a Lambertian convolution into an irradiance cube and a GGX convolution
# per level — the pipeline three.js's PMREM is), and both PBR probes improved:
# jpg 0.789 -> 0.585 (corr 0.759 -> 0.863), hdr 2.447 -> 1.977 (corr 0.987 ->
# 0.989). The bounds below are the improved numbers with a little room.
MIN_CORRELATION = {"jpg": 0.80, "hdr": 0.98}
# The mirror probes (round 60): `envmap = true` models — three.js's
# `MeshBasicMaterial({ envMap })`, a raw reflection — under a jpg and under six
# cube files. No PMREM on either side, so these agree closely; the cube source
# goes through the 256-face resample and reads a touch softer.
# The mirror probes: `envmap = true` models sample the scene's equirectangular
# image, where three.js samples its cube face directly — so a six-face source
# reads sharper in three.js than the four-faces-wide stitched image can. The
# bounds hold the measured numbers (mirror-cube 1.847) so a drift of this size
# is caught; before round 62 the committed mirror-cube frame was a *different*
# render (the spheres were still Standard PBR there, reflecting the 256-face
# cube rather than the equirect: MAD 0.900), which is why the bound was loose.
MIRROR = {"mirror-jpg": (0.60, 0.95), "mirror-cube": (2.00, 0.95)}


def colour_name(pixel) -> str:
    return min(COLOURS, key=lambda k: sum((int(pixel[i]) - COLOURS[k][i]) ** 2 for i in range(3)))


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


def check_frame(kind: str, midori_png: Path) -> list[str]:
    """The orientation and agreement checks for one probe frame."""
    failures: list[str] = []
    ours = Image.open(midori_png).convert("RGB")
    ref = Image.open(PROBE / f"reference/three-{kind}-512x256.png").convert("RGB")
    if kind.startswith("mirror-"):
        mad, corr = agreement(ref, ours)
        max_mad, min_corr = MIRROR[kind]
        if corr < min_corr or mad > max_mad:
            failures.append(f"{kind}: MAD {mad:.3f} (at most {max_mad}), correlation {corr:.4f} (at least {min_corr}) — the mirror is not three.js's")
        print(f"envmap-probe: {kind}: MAD {mad:.3f} correlation {corr:.4f}")
        return failures
    if kind == "directions":
        for what, ((x, y), want) in DIRECTIONS.items():
            got = colour_name(np.array(ours)[y, x])
            if got != want:
                failures.append(f"directions {what}: midori reflects {got}, three.js {want}")
        return failures
    mad, corr = agreement(ref, ours)
    centre = [int(v) for v in np.array(ours)[128, 150]]
    if max(abs(c - t) for c, t in zip(centre, THREE_JS[kind])) > 12:
        failures.append(f"{kind}: the chrome sphere's centre reads {centre} against three.js {THREE_JS[kind]}")
    if corr < MIN_CORRELATION[kind]:
        failures.append(f"{kind}: correlation {corr:.4f} below {MIN_CORRELATION[kind]} — the reflection is not where three.js's is")
    print(f"envmap-probe: {kind}: MAD {mad:.3f} correlation {corr:.4f}; chrome centre {centre} against {THREE_JS[kind]} (the blur is the recorded gap)")
    return failures


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--timeout", type=int, default=600)
    args = parser.parse_args(argv)
    if args.selftest:
        return selftest()
    if not BINARY.is_file():
        print(f"envmap-probe: {BINARY} is not built on this host — set MIDORI_BIN to the midori binary", file=sys.stderr)
        return EXIT_UNUSABLE
    failures: list[str] = []
    for kind in ("directions", "jpg", "hdr", "mirror-jpg", "mirror-cube"):
        out = Path(f"/tmp/envmap-probe-{kind}.png")
        try:
            render(PROBE / f"probe-{kind}.toml", out, args.timeout)
        except RuntimeError as error:
            failures.append(str(error))
            continue
        failures.extend(check_frame(kind, out))
    for failure in failures:
        print(f"✗ {failure}")
    if failures:
        return EXIT_FAILED
    print("envmap-probe: the sky reflects where three.js reflects it, from a jpg and from an .hdr")
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(cond: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not cond:
            print(f"✗ envmap-probe selftest: {what}")
            raise SystemExit(EXIT_FAILED)

    for kind in ("directions", "jpg", "hdr", "mirror-jpg", "mirror-cube"):
        png = PROBE / f"reference/midori-{kind}-512x256.png"
        expect(png.is_file(), f"the {kind} frame is committed")
        if png.is_file():
            failures = check_frame(kind, png)
            expect(not failures, "; ".join(failures))
            if kind in MIDORI:
                expect([int(v) for v in np.array(Image.open(png).convert("RGB"))[128, 150]] == MIDORI[kind],
                       f"the committed {kind} chrome centre reads MIDORI's recorded value")
    light = (ROOT / "packages/midori-light/src/lib.rs").read_text(encoding="utf-8")
    light_squashed = " ".join(light.split())
    expect("4 => [s, -t, -1.0], // the face Bevy reads for +Z holds −z" in light_squashed
           and "_ => [-s, -t, 1.0], // and the one it reads for −Z holds +z" in light_squashed,
           "the two Z faces are filled the way round the directions probe found (rustfmt realigns the comments; whitespace is squashed)")
    expect("fn equirect_to_room(image: &Image) -> Option<EquirectRoom>" in light, "an equirectangular image becomes a cube")
    expect("TextureFormat::Rgba32Float => {" in light, "an .hdr keeps its floats")
    expect("EQUIRECT_FACE: u32 = 256" in light, "at the studio's face width")
    expect("PendingEnvironment" in light and "finish_environments.before(project_environments)" in light,
           "the cube is mounted once the image is in, before the cameras take it")
    expect("midori_plugin::SceneImage(handle.clone())" in light, "and the still waits for the image")
    basic = (ROOT / "packages/midori-model/src/basic.rs").read_text(encoding="utf-8")
    wesl_path = ROOT / "packages/midori-model/basic.wesl"
    if wesl_path.is_file():
        wesl = wesl_path.read_text(encoding="utf-8")
        expect("if (material.mode == 5u) {" in wesl and "rgb = material.base_color.rgb * env.rgb;" in wesl,
               "the reflection mode is three.js's Basic envMap: the material's colour times the sky at reflect(-V, N)")
        expect("let reflected = reflect(-v_env, n_env);" in wesl, "the reflection vector is three.js's reflect(-viewDir, normal)")
    expect("pub const ENVMAP: u32 = 5;" in basic and "pub fn envmap(environment: Handle<Image>) -> Self" in basic,
           "the material speaks the reflection mode")
    model = (ROOT / "packages/midori-model/src/lib.rs").read_text(encoding="utf-8")
    expect("pub envmap: Option<EnvmapSpec>," in model and "pub struct ModelEnvmap(pub EnvmapSpec);" in model,
           "`envmap = true` is a document option on a model node (or a { mips } table: a hand-made chain, round 61)")
    expect("fn compose_envmap_mips(" in model and "midori_plugin::image_with_chain(data, width, height, levels)" in model,
           "a mips table is composed into one equirect per level, stacked as a chain nothing regenerates")
    expect("BasicMaterial::envmap(environment)" in model, "and the dress mirrors the scene's equirect (or the node's chain) on such a node's meshes")
    expect("pub faces: Option<[String; 6]>," in light, "six cube files are an environment source")
    expect("midori_plugin::SceneEquirect(equirect_handle)" in light, "the equirect image is published for the mirror")
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    expect('"hdr",' in cargo, "the hdr decoder is enabled (70 examples light with an .hdr)")
    print(f"envmap-probe selftest: {checks} assertions passed")
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
