#!/usr/bin/env python3
"""resize_lane.py — the runtime resize, as a windowed lane against three.js.

The headless `board three cube portrait` lane proves midori draws the right
picture when the *document* declares 720x1280. This lane proves the other
half: a scene that declares 1280x720, opened in a window, then resized to
720x1280 at runtime — `run --screenshot … --resize 720x1280` — draws the same
picture. The path is the real one: winit resizes the window, `WindowResized`
goes out, Bevy's `camera_system` refits the projection, the capture follows
two calm frames later.

    python3 tools/resize_lane.py scenes/threejs/webgl_geometry_cube/scene.toml

The scene's declared size is read from the document; the resize target and
the reference frames are the cube example's portrait pair (captured by
`capture_resize.py` through the adapter's own `onWindowResize`). Bounds are
`scene-portrait.board.toml`'s, which were measured against those frames.

Exit codes: 0 both moments agree / 1 a moment disagrees or the run failed /
2 the arguments could not be used.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path

import board
import still

ROOT = still.ROOT
REFERENCE = ROOT / "scenes/threejs/webgl_geometry_cube/reference"
PORTRAIT_SPEC = ROOT / "scenes/threejs/webgl_geometry_cube/scene-portrait.board.toml"

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2


def bounds(spec: dict) -> dict:
    """The portrait board's silhouette and agreement bounds, by moment."""
    out: dict[float, dict] = {}
    for kind in ("silhouette", "agreement"):
        for entry in spec.get(kind, []):
            at = float(entry["at"])
            slot = out.setdefault(at, {})
            if kind == "silhouette":
                slot.setdefault("silhouette", []).append(float(entry["at_least"]))
            else:
                slot.setdefault("agreement", []).append((float(entry["max_mean_difference"]), float(entry["min_correlation"])))
    return out


def declared_size(scene: Path) -> tuple[int, int]:
    """The window the scene document declares: `[window] width` and `height`.

    Read from the scene itself, not from a still spec — `still.window_size`
    reads a `*.still.toml`'s `size`, and a scene path handed to it falls to
    the 1280x720 default, which happened to equal this scene's declaration
    (resize-r3: the Xvfb screen was sized by coincidence).
    """
    import tomllib
    try:
        document = tomllib.loads(scene.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise board.Unusable(f"cannot read the scene {scene}: {error}") from error
    window = document.get("window", {})
    width, height = window.get("width"), window.get("height")
    if not (isinstance(width, int) and isinstance(height, int) and width > 0 and height > 0):
        raise board.Unusable(f"{scene}: [window] must declare a positive width and height, found {width!r} x {height!r}")
    return width, height


def screen_fitting(a: tuple[int, int], b: tuple[int, int]) -> tuple[int, int]:
    """The smallest screen that shows either window whole: the per-axis
    maximum of the two. `display_command` adds its own margin on top."""
    return max(a[0], b[0]), max(a[1], b[1])


def capture(scene: Path, at: float, size: tuple[int, int], timeout: int, out: Path) -> None:
    """One windowed screenshot, resized to `size` before the capture.

    The Xvfb screen must show both the declared and the resized window
    whole: a screen that only fits the declared 1280x720 would clip a
    720x1280 resize to 720 tall, and the capture would be a cropped cube.
    """
    import os
    import shutil
    fits = screen_fitting(declared_size(scene), size)
    launch = still.display_command(bool(os.environ.get("DISPLAY")), shutil.which("xvfb-run"), still.has_vulkan_driver(), fits)
    command = render_command_windowed(launch, scene, out, 0, timeout, at, size)
    run = subprocess.run(command, cwd=ROOT, check=False, timeout=timeout + 120)
    if run.returncode != 0 or not out.is_file():
        raise board.RenderFailed(f"the windowed run at second {at:g} exited with {run.returncode} and wrote no frame at {out}")


def render_command_windowed(launch, scene, out, frames, timeout, at, size):
    return still.render_command(launch, scene, out, frames, timeout, headless=False, at=at, resize=size)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="the scene to run windowed (required unless --selftest)")
    parser.add_argument("--width", type=int, default=720)
    parser.add_argument("--height", type=int, default=1280)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--selftest", action="store_true")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    if arguments.scene is None:
        parser.error("a scene is required (or --selftest)")
    scene = arguments.scene.resolve()
    if not scene.is_file():
        print(f"resize-lane: {scene} does not exist", file=sys.stderr)
        return EXIT_UNUSABLE
    size = (arguments.width, arguments.height)
    spec = board.load_spec(PORTRAIT_SPEC)
    limits = bounds(spec)
    frames = {0.0: REFERENCE / f"three-frame-000-{size[0]}x{size[1]}.png", 1.0: REFERENCE / f"three-frame-060-{size[0]}x{size[1]}.png"}
    # The bounds were measured against one reference pair. Without frames for
    # this size there is nothing to board against — said here, before any
    # window opens, not as a traceback from the image loader (resize-r3).
    for at, reference in frames.items():
        if not reference.is_file():
            print(f"resize-lane: no reference frame for {size[0]}x{size[1]} at second {at:g}: {reference} "
                  f"(capture it with tools/capture_resize.py, then board it)", file=sys.stderr)
            return EXIT_UNUSABLE
    if (limits and any(at not in limits for at in frames)):
        print(f"resize-lane: {PORTRAIT_SPEC.name} has no bounds for every moment", file=sys.stderr)
        return EXIT_UNUSABLE
    results: list[board.Expectation] = []
    with tempfile.TemporaryDirectory(prefix="resize-lane-") as scratch:
        for at, reference in frames.items():
            out = Path(scratch) / f"resized-t{at:g}.png"
            try:
                capture(scene, at, size, arguments.timeout, out)
            except board.RenderFailed as error:
                print(f"✗ {error}")
                return EXIT_FAILED
            theirs = board.load_frame(reference)
            ours = board.load_frame(out)
            label = f"runtime-resized {size[0]}x{size[1]} at second {at:g}"
            if (theirs.width, theirs.height) != (ours.width, ours.height):
                results.append(board.Expectation(f"{label}: size", False, f"the reference is {theirs.width}x{theirs.height}, the frame {ours.width}x{ours.height}"))
                continue
            for least in limits[at]["silhouette"]:
                o = board.overlap(theirs, ours, 8)
                results.append(board.Expectation(f"{label}: outline IoU {o['iou']:.6f}", o["iou"] >= least, f"expected at least {least}"))
            for max_mad, min_corr in limits[at]["agreement"]:
                a = board.agreement(theirs, ours, None)
                weakest = min(a["channels"])
                ok = a["difference"] <= max_mad and weakest >= min_corr
                detail = f"MAD {a['difference']:.6f} (at most {max_mad}), weakest-channel correlation {weakest:.6f} (at least {min_corr})"
                results.append(board.Expectation(f"{label}: {detail}", ok, "outside the bounds"))
    passed = sum(1 for r in results if r.holds)
    failed = len(results) - passed
    for r in results:
        print(("✓ " if r.holds else "✗ ") + r.name + ("" if r.holds else f": {r.detail}"))
    print(f"resize-lane: {passed} passed, {failed} failed ({scene.name})")
    # The audit reads this body: a printed ✗ must reach a failure return here,
    # not only inside a helper (resize-r3 follow-up).
    if failed or not results:
        return EXIT_FAILED
    return EXIT_OK


def verdict(results: list[board.Expectation]) -> int:
    """The exit a set of checked claims earns. An empty list is not a pass:
    a lane that checked nothing proved nothing, so it counts as failed."""
    failed = len(results) - sum(1 for r in results if r.holds)
    if failed or not results:
        return EXIT_FAILED
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    spec = board.load_spec(PORTRAIT_SPEC)
    limits = bounds(spec)
    expect(set(limits) == {0.0, 1.0}, "the portrait spec has two moments")
    expect(all(len(v["silhouette"]) == 1 and len(v["agreement"]) == 1 for v in limits.values()), "one silhouette and one agreement bound per moment")
    # The lane's command carries the resize, and the headless lane refuses it.
    command = still.render_command([], PORTRAIT_SPEC.with_name("scene.toml"), Path("/tmp/x.png"), 0, 60, headless=False, at=0.0, resize=(720, 1280))
    expect(command[command.index("--resize") + 1] == "720x1280", "the windowed command carries --resize WIDTHxHEIGHT")
    try:
        still.render_command([], PORTRAIT_SPEC.with_name("scene.toml"), Path("/tmp/x.png"), 0, 60, headless=True, at=0.0, resize=(720, 1280))
        raised = False
    except ValueError:
        raised = True
    expect(raised, "the headless lane refuses --resize")
    plain = still.render_command([], PORTRAIT_SPEC.with_name("scene.toml"), Path("/tmp/x.png"), 0, 60, headless=False, at=0.0)
    expect("--resize" not in plain, "no --resize when none is asked")
    # The declared size comes from the scene's own [window], not from a
    # default that happens to match (resize-r3).
    cube = PORTRAIT_SPEC.with_name("scene.toml")
    expect(declared_size(cube) == (1280, 720), "scene.toml declares 1280x720")
    portrait = PORTRAIT_SPEC.with_name("scene-portrait.toml")
    expect(declared_size(portrait) == (720, 1280), "scene-portrait.toml declares 720x1280 — a default would have said 1280x720")
    import tempfile
    with tempfile.TemporaryDirectory(prefix="resize-lane-selftest-") as scratch:
        bad = Path(scratch) / "bad.toml"
        bad.write_text('schema = 1\nid = "x"\n[window]\nwidth = 0\nheight = 5\n', encoding="utf-8")
        try:
            declared_size(bad)
            refused = False
        except board.Unusable:
            refused = True
        expect(refused, "a scene with no positive width and height is refused")
    expect(screen_fitting((1280, 720), (720, 1280)) == (1280, 1280), "the screen shows both windows whole: per-axis maximum")
    expect(screen_fitting((100, 100), (1000, 50)) == (1000, 100), "and is not merely the larger window's size")
    # main() refuses a size that has no reference pair — before any window
    # opens, with a message, not a traceback (resize-r3: --width/--height
    # were dead for every value but the captured one).
    import contextlib
    import io
    said = io.StringIO()
    with contextlib.redirect_stderr(said):
        outcome = main(["--width", "640", "--height", "480", str(cube)])
    expect(outcome == EXIT_UNUSABLE, "a size with no reference frames is EXIT_UNUSABLE")
    expect("no reference frame" in said.getvalue(), "and says which frame is missing")
    # The verdict is a pure function of the claims: all holding passes, one
    # failing fails, and none at all fails — an empty lane is not a pass.
    holding = board.Expectation("a", True, "")
    expect(verdict([holding, board.Expectation("b", True, "")]) == EXIT_OK, "all claims holding pass")
    expect(verdict([holding, board.Expectation("c", False, "why")]) == EXIT_FAILED, "one failing claim fails")
    expect(verdict([]) == EXIT_FAILED, "no claims at all fails: a lane that checked nothing proved nothing")
    print(f"resize-lane selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
