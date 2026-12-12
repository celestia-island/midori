#!/usr/bin/env python3
"""still — render a scene with the real `midori` binary and check the still.

This is the one verification that proves the engine renders: every other gate
is headless. It runs the actual windowed executable on an actual scene, saves
one frame, and asserts what that frame contains (`check_still.py`, against the
`*.still.toml` spec next to the scene).

    just still scenes/shapes.toml
    python3 tools/still.py scenes/hello.toml --out /tmp/hello.png --frames 12
    python3 tools/still.py --selftest

Where there is no display (a build host, CI), the binary runs under Xvfb; it
needs a Vulkan driver, and the software one (lavapipe) is enough. The build and
the run happen on the host on purpose: the container lane has neither a
display nor a Vulkan driver, so it cannot render.

The capture is not taken at a fixed frame. Nothing that needs a render
pipeline is drawn until the pipeline is compiled, and a software driver takes
its time over that: measured with the capture forced to a frame number,
three to six runs per frame, frames up to 5 of `shapes.toml` were never
complete, and every frame number tried from 6 to 15 came out incomplete in
some runs. So the binary waits until the renderer has nothing left to
compile, and `--frames` only says "not before this frame". The still is
written as `.png`, and a path that does not end so is refused before
anything is made for it.

Exit codes: 0 the still shows what the scene says / 1 an expectation failed /
2 the render did not produce a still / 3 a prerequisite is missing or an
argument is wrong. Every command is run without a shell.
"""

from __future__ import annotations

import argparse
import os
import hashlib
import shlex
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPEC_SUFFIX = ".still.toml"
CHECK = ROOT / "tools" / "check_still.py"

EXIT_FAILED = 1
EXIT_RENDER_FAILED = 2
EXIT_PREREQUISITE = 3

ICD_DIRECTORIES = (Path("/usr/share/vulkan/icd.d"), Path("/etc/vulkan/icd.d"))


class Prerequisite(Exception):
    """Something the render needs is missing. The message says what."""


def scene_paths(scene: Path, cwd: Path, root: Path) -> tuple[Path, Path]:
    """The scene and its still spec. A relative path is tried against the
    working directory first, then against the repository root."""
    candidates = [scene] if scene.is_absolute() else [cwd / scene, root / scene]
    resolved = next((path for path in candidates if path.is_file()), None)
    if resolved is None:
        raise Prerequisite(f"no scene at {scene}")
    return resolved.resolve(), resolved.with_name(resolved.stem + SPEC_SUFFIX)


def display_command(has_display: bool, xvfb_run: str | None, has_vulkan_driver: bool, window: tuple[int, int]) -> list[str]:
    """How to launch the binary: directly, or under Xvfb with no display."""
    if has_display:
        return []
    if xvfb_run is None:
        raise Prerequisite(
            "no DISPLAY and no xvfb-run: install xvfb, or run on a machine with a display"
        )
    if not has_vulkan_driver:
        raise Prerequisite(
            "no Vulkan driver found: install mesa-vulkan-drivers (lavapipe is enough)"
        )
    # Room for the window and whatever the server puts around it.
    width, height = window[0] + 160, window[1] + 160
    return [xvfb_run, "-a", "-s", f"-screen 0 {width}x{height}x24"]


def views(spec_path: Path) -> int:
    """How many views the spec asks for — one unless it says otherwise."""
    try:
        spec = tomllib.loads(spec_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return 1
    asked = spec.get("views")
    return int(asked) if isinstance(asked, int) and asked > 1 else 1


def moment(spec_path: Path) -> float:
    """The instant a still is of: second zero unless its spec names another.

    A still is a reproducible picture, not wherever the wall clock happened to
    get to while the shader compiler ran. An animated scene gives a different
    picture every run unless this is pinned; a spec that says `at = 2.0` asks
    for second two, and an omitted `at` asks for second zero.
    """
    try:
        spec = tomllib.loads(spec_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return 0.0
    at = spec.get("at", 0.0)
    return float(at) if isinstance(at, (int, float)) else 0.0


def render_command(
    launch: list[str],
    scene: Path,
    out: Path,
    frames: int,
    timeout: int,
    headless: bool = False,
    at: float | None = None,
    views: int = 1,
    resize: tuple[int, int] | None = None,
) -> list[str]:
    """The command that builds and runs the scene. A list, never a shell line.

    Two lanes, one checker: `run --screenshot` opens a window and needs a
    display server, `render` draws into a texture and needs neither. The
    picture is the same — measured byte for byte on `scenes/hello.toml` — so
    whichever lane a machine can run, the expectations are the ones beside the
    scene.
    """
    pinned = ["--at", f"{at:g}"] if at is not None else []
    # `--views N` writes N pictures of one scene from N places around its
    # look-at point: the acceptance line M0 asks for, and nothing in the
    # repository ran it until this spec did.
    around = ["--views", str(views)] if views > 1 else []
    # `--resize WxH` resizes the window once mounted, before the capture:
    # the runtime resize path, windowed only. Refused for the headless lane,
    # which draws into a texture of the declared size and has no window.
    if resize is not None and headless:
        raise ValueError("--resize needs a window; the headless lane has none")
    resized = ["--resize", f"{resize[0]}x{resize[1]}"] if resize is not None else []
    if headless:
        return [
            "cargo",
            "run",
            "--quiet",
            "--offline",
            "--locked",
            "--package",
            "midori-cli",
            "--",
            "render",
            str(scene),
            "--out",
            str(out),
            "--frames",
            str(frames),
            "--timeout",
            str(timeout),
            *pinned,
            *around,
        ]
    return [
        *launch,
        "cargo",
        "run",
        "--quiet",
        "--offline",
        "--locked",
        "--package",
        "midori-cli",
        "--",
        "run",
        str(scene),
        "--screenshot",
        str(out),
        "--frames",
        str(frames),
        "--timeout",
        str(timeout),
        *pinned,
        *around,
        *resized,
    ]


def has_vulkan_driver(directories: tuple[Path, ...] = ICD_DIRECTORIES) -> bool:
    # `glob` is lazy: ask whether any directory *yields* a manifest, not
    # whether it can make a generator (it always can).
    return any(any(directory.glob("*.json")) for directory in directories if directory.is_dir())


def window_size(spec_path: Path) -> tuple[int, int]:
    """The image size the spec expects, for sizing the virtual screen."""
    try:
        spec = tomllib.loads(spec_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise Prerequisite(f"cannot read the still spec {spec_path}: {error}") from error
    size = spec.get("size", [1280, 720])
    if not isinstance(size, list) or len(size) != 2 or not all(isinstance(n, int) and n > 0 for n in size):
        raise Prerequisite(f"{spec_path}: `size` must be two positive numbers")
    return int(size[0]), int(size[1])


def prepare_output(out: Path) -> None:
    """Makes sure `out` can be written, and removes a stale copy: a file left
    by an earlier run must not pass this one.

    The path is checked before anything is made for it, the way the binary
    checks it: a still is written as `.png`, and nothing else."""
    if out.suffix.lower() != ".png":
        raise Prerequisite(
            f"{out}: the still is written as `.png`; give the path that extension"
        )
    try:
        out.parent.mkdir(parents=True, exist_ok=True)
        if out.exists():
            out.unlink()
    except OSError as error:
        raise Prerequisite(f"cannot write the still to {out}: {error}") from error


def exit_from_check(code: int) -> int:
    """What this tool exits with when the checker exited with `code`.

    The checker's own codes mean the same here — 0 holds, 1 an expectation
    failed, 2 the still or the spec could not be used — so they pass through.
    Anything else is not a verdict this tool knows how to report, and is
    never reported as a pass.
    """
    return code if code in (0, EXIT_FAILED, EXIT_RENDER_FAILED) else EXIT_RENDER_FAILED


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    with tempfile.TemporaryDirectory(prefix="still-selftest-") as scratch:
        root = Path(scratch)
        (root / "scenes").mkdir()
        scene = root / "scenes" / "demo.toml"
        scene.write_text('schema = 1\nid = "demo"\n[[nodes]]\nid = "n"\nkind = "ui.node"\n', encoding="utf-8")
        (root / "scenes" / "demo.still.toml").write_text("size = [4, 2]\n", encoding="utf-8")

        # A scene is found from the working directory and from the repository
        # root, and its spec is the sibling with the suffix.
        found, spec = scene_paths(Path("scenes/demo.toml"), cwd=root, root=root / "elsewhere")
        expect(found == scene.resolve() and spec.name == "demo.still.toml", "relative to cwd")
        found, _ = scene_paths(Path("scenes/demo.toml"), cwd=root / "elsewhere", root=root)
        expect(found == scene.resolve(), "relative to the repository root")
        found, _ = scene_paths(scene, cwd=root / "elsewhere", root=root / "elsewhere")
        expect(found == scene.resolve(), "absolute")
        try:
            scene_paths(Path("scenes/missing.toml"), cwd=root, root=root)
            raise AssertionError("a missing scene is a prerequisite failure")
        except Prerequisite:
            expect(True, "missing scene")
        expect(window_size(spec) == (4, 2), "the spec's size reaches the screen size")
        expect(moment(spec) == 0.0, "a still without `at` is pinned to second zero")
        spec.write_text("size = [4, 2]\nat = 2.5\n", encoding="utf-8")
        expect(moment(spec) == 2.5, "a named moment reaches the renderer")

        # With a display, nothing is put in front of the binary.
        expect(display_command(True, None, False, (320, 240)) == [], "display: run directly")
        # Without one, Xvfb and a driver are both required…
        for xvfb, driver, complaint in [
            (None, True, "no xvfb-run"),
            ("/usr/bin/xvfb-run", False, "no Vulkan driver"),
        ]:
            try:
                display_command(False, xvfb, driver, (320, 240))
                raise AssertionError(f"expected: {complaint}")
            except Prerequisite as error:
                expect(complaint in str(error), str(error))
        # …and the screen is sized around the window.
        expect(
            display_command(False, "/usr/bin/xvfb-run", True, (320, 240))
            == ["/usr/bin/xvfb-run", "-a", "-s", "-screen 0 480x400x24"],
            "xvfb command",
        )
        drivers = root / "icd"
        expect(not has_vulkan_driver((drivers,)), "no driver directory")
        drivers.mkdir()
        expect(not has_vulkan_driver((drivers,)), "an empty driver directory")
        (drivers / "lvp_icd.x86_64.json").write_text("{}", encoding="utf-8")
        expect(has_vulkan_driver((drivers,)), "a driver manifest")

        # The render command is a list of arguments — a scene path with spaces
        # or a semicolon in it is one argument, not a shell line.
        command = render_command(["xvfb-run", "-a"], Path("/tmp/a b;rm.toml"), Path("/tmp/o.png"), 12, 60)
        expect(Path("/tmp/a b;rm.toml") in map(Path, command), "the scene is one argument")
        expect(command[command.index("--offline") + 1] == "--locked", "offline and locked")
        expect(command[command.index("--") + 1] == "run", "arguments after the binary")
        # The headless lane names the same scene and the same still, and puts
        # nothing in front of the binary: no Xvfb, no display.
        headless = render_command([], Path("/tmp/a b.toml"), Path("/tmp/o.png"), 3, 60, headless=True)
        pinned = render_command([], Path("/tmp/a.toml"), Path("/tmp/o.png"), 0, 60, at=2.5)
        expect(pinned[pinned.index("--at") + 1] == "2.5", "the moment is passed")
        expect("--at" not in render_command([], Path("/tmp/a.toml"), Path("/tmp/o.png"), 0, 60), "and only when a spec names one")
        expect(headless[headless.index("--") + 1] == "render", "the headless verb")
        expect(str(Path("/tmp/o.png")) in headless, "the same still path")
        expect("--screenshot" not in headless, "no window to screenshot")
        expect(headless[0] == "cargo", "nothing in front of the binary")
        expect("--timeout" in command and "60" in command, "the timeout is passed through")

        # The checker's verdict is passed on as it is, and nothing odd is a pass.
        expect([exit_from_check(code) for code in (0, 1, 2)] == [0, 1, 2], "check codes pass through")
        expect(exit_from_check(3) == EXIT_RENDER_FAILED, "an unknown check code is not a pass")
        expect(exit_from_check(-9) == EXIT_RENDER_FAILED, "a killed checker is not a pass")
        # A command line is logged the way a shell would show its arguments.
        expect(
            shlex.join(["xvfb-run", "a b.png", "c;d"]) == "xvfb-run 'a b.png' 'c;d'",
            "arguments with spaces are quoted in the log line",
        )

        # A path the binary would refuse is refused here first, before a
        # directory is made for it.
        for bad in (root / "shots" / "still", root / "shots" / "still.jpg"):
            try:
                prepare_output(bad)
                raise AssertionError(f"expected {bad.name} to be refused")
            except Prerequisite as error:
                expect("written as `.png`" in str(error), str(error))
        expect(not (root / "shots").exists(), "nothing was made for a refused path")

        # A stale still is removed, an unwritable destination is a prerequisite
        # failure rather than a traceback.
        out = root / "stills" / "demo.png"
        prepare_output(out)
        out.write_bytes(b"old")
        prepare_output(out)
        expect(not out.exists(), "stale still removed")
        try:
            prepare_output(Path("/proc/midori/no/such/dir/demo.png"))
            raise AssertionError("expected an unwritable destination to fail")
        except Prerequisite as error:
            expect("cannot write the still" in str(error), str(error))

    print(f"still selftest: {checks} assertions passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="the scene document to render")
    parser.add_argument("--out", type=Path, help="where the PNG goes")
    parser.add_argument(
        "--frames",
        type=int,
        default=0,
        help="not before this frame (the capture already waits for the renderer)",
    )
    parser.add_argument("--timeout", type=int, default=120, help="seconds to wait for the capture")
    parser.add_argument(
        "--headless",
        action="store_true",
        help="draw into a texture instead of a window: no display server needed",
    )
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic, then exit")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.scene is None:
        parser.error("a scene is required (or --selftest)")
    if args.frames < 0 or args.timeout < 1:
        parser.error("--frames must be ≥ 0 and --timeout ≥ 1")

    try:
        scene, spec = scene_paths(args.scene, cwd=Path.cwd(), root=ROOT)
        if not spec.is_file():
            raise Prerequisite(f"no still spec next to the scene: expected {spec.name}")
        out = args.out or (Path(os.environ.get("CARGO_TARGET_DIR") or (ROOT / "target")) / "stills" / f"{scene.stem}.png")
        prepare_output(out)
        launch = [] if args.headless else display_command(
            bool(os.environ.get("DISPLAY")),
            shutil.which("xvfb-run"),
            has_vulkan_driver(),
            window_size(spec),
        )
    except Prerequisite as error:
        print(f"still: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE

    spec_path = scene.with_name(scene.stem + SPEC_SUFFIX)
    asked = views(spec_path)
    command = render_command(
        launch,
        scene,
        out.resolve(),
        args.frames,
        args.timeout,
        headless=args.headless,
        at=moment(spec_path),
        views=asked,
    )
    print(f"still: {shlex.join(command)}", file=sys.stderr)
    # A wall-clock bound, independent of the application: its own timeout only
    # fires between frames, so an application that stops producing frames
    # would otherwise be waited on forever.
    try:
        run = subprocess.run(command, cwd=ROOT, check=False, timeout=args.timeout + 120)
    except subprocess.TimeoutExpired:
        print(
            f"still: the render did not finish within {args.timeout + 120} s; killed",
            file=sys.stderr,
        )
        return EXIT_RENDER_FAILED
    # With several views the renderer writes `out-stem-1.png … -N.png` and no
    # `out` at all: the name it was given is the stem.
    wanted = out if asked <= 1 else None
    wrote = wanted.is_file() if wanted is not None else bool(
        list(out.parent.glob(f"{out.stem}-*.png"))
    )
    if run.returncode != 0 or not wrote:
        state = "wrote an empty" if out.is_file() and out.stat().st_size == 0 else "did not write a"
        print(f"still: the render exited with {run.returncode} and {state} still at {out}", file=sys.stderr)
        return EXIT_RENDER_FAILED

    # Every view is checked against the same expectations: a scene looks like
    # the scene from wherever it is looked at, and a view whose colours are
    # wrong is a view of something else.
    checked = [out]
    if asked > 1:
        checked = sorted(out.parent.glob(f"{out.stem}-*.png"))
    wrong = 0
    for picture in checked:
        check = subprocess.run(
            [sys.executable, str(CHECK), str(spec), str(picture)], check=False
        )
        wrong = max(wrong, exit_from_check(check.returncode))
    # Several views: every one has to be there, and they have to differ — a
    # `--views 4` that wrote four copies of one picture would pass every colour
    # assertion the spec makes.
    if asked > 1:
        pictures = [p for p in sorted(out.parent.glob(f"{out.stem}-*.png"))]
        if len(pictures) != asked:
            print(
                f"still: asked for {asked} views and found {len(pictures)} picture(s)",
                file=sys.stderr,
            )
            return EXIT_RENDER_FAILED
        digests = set()
        for picture in pictures:
            digests.add(hashlib.sha256(picture.read_bytes()).hexdigest())
        if len(digests) != asked:
            print(
                f"still: the {asked} views are {len(digests)} distinct picture(s): "
                "a view that repeats another is not a view",
                file=sys.stderr,
            )
            return EXIT_RENDER_FAILED
        print(f"still: {asked} views, {len(digests)} distinct", file=sys.stderr)
    return wrong


if __name__ == "__main__":
    raise SystemExit(main())
