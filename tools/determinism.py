#!/usr/bin/env python3
"""determinism — the same scene, the same steps, the same bytes, twice.

M2 asks that a physics scene produce the same ten thousand steps bit for bit.
A measurement taken once is a story; this is the check that keeps it true. It
runs the real binary twice from a clean start, compares the traces byte for
byte, and then runs a *changed* scene to prove the comparison is not passing on
a constant.

    python3 tools/determinism.py scenes/physics/fall.toml --steps 10000
    python3 tools/determinism.py --selftest

What it checks:

1. **Two runs agree, byte for byte.** Both traces are hashed; they must be the
   same hash *and* the same length. (A hash alone would not notice a file that
   was truncated and re-hashed equal, which cannot happen — but a length is free.)
2. **The end state is physical.** The last line of each node is read, and the
   bodies are where a floor and gravity put them: nothing is below the floor.
3. **A changed scene disagrees.** One number in a scratch copy is changed, and
   the trace must differ — otherwise the first check is comparing nothing to
   nothing.
4. **The number of steps is the number of steps.** Every step from 0 to `--steps`
   appears for every node, in order.

Exit codes: 0 every check held / 1 one did not / 2 the arguments could not be
used / 3 a prerequisite is missing or the binary would not run.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import tomllib
import still
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3


class Failed(Exception):
    """A check did not hold. The message says what was seen."""


def digest(path: Path) -> tuple[str, int]:
    """A file's hash and size."""
    hasher = hashlib.sha256()
    size = 0
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            hasher.update(block)
            size += len(block)
    return hasher.hexdigest(), size


def read_trace(path: Path) -> dict[str, list[tuple[int, tuple[float, float, float]]]]:
    """The trace as `node -> [(step, (x, y, z)), ...]`, in file order."""
    lines = path.read_text(encoding="utf-8").splitlines()
    if not lines or lines[0] != "step,node,x,y,z":
        raise Failed(f"{path.name} does not start with the header this tool reads")
    by_node: dict[str, list[tuple[int, tuple[float, float, float]]]] = {}
    for number, line in enumerate(lines[1:], start=2):
        if not line.strip():
            continue
        parts = line.split(",")
        if len(parts) != 5:
            raise Failed(f"{path.name}:{number} has {len(parts)} fields, not five")
        try:
            step = int(parts[0])
            at = (float(parts[2]), float(parts[3]), float(parts[4]))
        except ValueError as error:
            raise Failed(f"{path.name}:{number}: {error}") from error
        by_node.setdefault(parts[1], []).append((step, at))
    return by_node


def run_once(binary: list[str], scene: Path, steps: int, out: Path) -> Path:
    """Runs the binary once, and returns the trace it wrote."""
    command = [*binary, "physics", str(scene), "--steps", str(steps), "--out", str(out)]
    environment = dict(os.environ)
    environment.pop("DISPLAY", None)
    done = subprocess.run(
        command, cwd=ROOT, env=environment, capture_output=True, text=True, timeout=1800
    )
    if done.returncode != 0:
        raise Failed(f"the run exited {done.returncode}: {done.stderr[-400:]}")
    if not out.is_file():
        raise Failed("the run wrote no trace")
    return out


def floor_of(scene: Path) -> tuple[float, float, str] | None:
    """The scene's own floor: the height of its top, and its half height.

    Read from the document rather than guessed. A `physics.body` with no mass is
    a floor — the scene puts it there and physics does not move it — so its top
    is `y + half_extents[1]`, and a ball of radius `r` rests at `top + r`. (This
    tool used to pass a magic `-50`; an independent review deleted the floor
    entirely and "nothing fell through" still passed, because no scene came near
    minus fifty.)
    """
    try:
        document = tomllib.loads(scene.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return None
    for node in document.get("nodes", []):
        if node.get("kind") != "physics.body":
            continue
        config = node.get("config", {})
        if config.get("mass", 1.0) != 0.0:
            continue
        half = config.get("half_extents")
        if not half:
            continue
        top = node.get("transform", {}).get("y", 0.0) + half[1]
        return (float(top), float(half[1]), node.get("id", "floor"))
    return None


def check(
    first: Path,
    second: Path,
    changed: Path,
    steps: int,
    floor: tuple[float, float, str] | None = None,
) -> list[str]:
    wrong: list[str] = []
    a_hash, a_size = digest(first)
    b_hash, b_size = digest(second)
    if a_hash != b_hash or a_size != b_size:
        wrong.append(
            f"the two runs differ: {a_hash[:16]} ({a_size} B) and {b_hash[:16]} ({b_size} B)"
        )
    c_hash, _ = digest(changed)
    if c_hash == a_hash:
        wrong.append(
            "a scene with a changed number produced the same trace — the comparison is not "
            "comparing anything"
        )
    # The steps are the steps, in order, for every node.
    try:
        by_node = read_trace(first)
    except Failed as error:
        return [*wrong, str(error)]
    if not by_node:
        return [*wrong, "the trace holds no nodes"]
    for node, rows in by_node.items():
        steps_seen = [step for step, _ in rows]
        if steps_seen != list(range(steps + 1)):
            wrong.append(
                f"`{node}` has {len(steps_seen)} rows and they are not 0..{steps} in order"
            )
            break
        if floor is not None:
            top, sink, floor_node = floor
            if node == floor_node:
                # The floor does not land on itself.
                continue
            below = [at for _, at in rows if at[1] < top - sink - 0.05]
            if below:
                wrong.append(
                    f"`{node}` went through the floor at y = {min(at[1] for at in below):.3f} "
                    f"(the floor's top is {top:g})"
                )
                break
            # A body that is meant to land has to *rest* on it. Required, not
            # merely checked when it happens to be already true: an independent
            # review raised a ball to y = 200000, watched it fall 58,670 units
            # over 10,000 steps without ever touching the floor, and this lane
            # printed "what lands rests on it" and exited 0 — the condition was
            # `if the last twelve samples are already identical`, so a body still
            # moving satisfied neither half and was skipped.
            tail = [at[1] for _, at in rows[-12:]]
            if len(tail) < 2:
                continue
            if max(tail) - min(tail) >= 1e-6:
                wrong.append(
                    f"`{node}` is still moving at the end (y = {tail[0]:.3f} → {tail[-1]:.3f}): "
                    f"the lane was asked to check a scene whose bodies land, and this one "
                    f"never did"
                )
                break
            resting = tail[-1]
            if not (top - 0.05 <= resting <= top + 3.0):
                wrong.append(
                    f"`{node}` came to rest at y = {resting:.3f}, which is not on the "
                    f"floor (its top is {top:g})"
                )
                break
    return wrong


def perturb(scene: Path, into: Path) -> Path:
    """A copy of the scene with one number changed: the negative control."""
    text = scene.read_text(encoding="utf-8")
    # The first gravity value is the cheapest number that changes the fall.
    changed, count = re.subn(
        r"gravity = \[0\.0, -9\.81, 0\.0\]", "gravity = [0.0, -9.0, 0.0]", text, count=1
    )
    if count == 0:
        raise Failed("this scene names no `gravity = [0.0, -9.81, 0.0]` to change")
    into.mkdir(parents=True, exist_ok=True)
    for path in scene.parent.iterdir():
        if path.is_file():
            shutil.copy2(path, into / path.name)
    target = into / scene.name
    target.write_text(changed, encoding="utf-8")
    return target


MOMENTS = (0.0, 0.6, 1.2)


def moments(binary: list[str], scene: Path, out: Path, timeout: int) -> Path:
    """One picture per instant, stacked with the instant written on each.

    A figure of "three moments" that does not say which is a figure a reader has
    to guess at. The stills come from the real binary at a pinned clock (`--at`),
    so the same scene gives the same three pictures every time.
    """
    from PIL import Image, ImageDraw

    pictures = []
    for at in MOMENTS:
        path = out / f"moment-{at:.2f}.png"
        # A screenshot opens a window: it needs a display, and the lanes have
        # used `xvfb-run` for that since the first still. (Without one the binary
        # exits 101 with "neither WAYLAND_DISPLAY nor … DISPLAY is set".)
        launch = still.display_command(
            bool(os.environ.get("DISPLAY")), shutil.which("xvfb-run"), still.has_vulkan_driver(), (1, 1)
        )
        command = [
            *launch, *binary, "run", str(scene), "--screenshot", str(path), "--at", str(at)
        ]
        done = subprocess.run(
            command, cwd=ROOT, capture_output=True, text=True, timeout=timeout
        )
        if done.returncode != 0 or not path.is_file():
            raise Failed(
                f"the still at {at} s exited {done.returncode}: {(done.stderr or '').strip()[-300:]}"
            )
        pictures.append((at, path))
    first = Image.open(pictures[0][1]).convert("RGB")
    width, height = first.size
    label = 22
    sheet = Image.new("RGB", (width, height * len(pictures) + label * len(pictures)), (11, 16, 32))
    draw = ImageDraw.Draw(sheet)
    for index, (at, path) in enumerate(pictures):
        top = index * (height + label)
        draw.text((8, top + 5), f"t = {at:.2f} s", fill=(230, 237, 243))
        sheet.paste(Image.open(path).convert("RGB"), (0, top + label))
    written = out / "moments.png"
    sheet.save(written)
    return written


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="the physics scene to run twice")
    parser.add_argument("--steps", type=int, default=10_000, help="how many steps to take")
    parser.add_argument("--out", type=Path, help="where the traces and the report go")
    parser.add_argument(
        "--steps-timeout",
        type=int,
        default=900,
        help="seconds one still may take, for --moments",
    )
    parser.add_argument(
        "--no-expect-rest",
        action="store_true",
        help="the scene is free fall: do not require a floor, or that bodies land on one",
    )
    parser.add_argument(
        "--moments",
        action="store_true",
        help="also write a labelled sheet of three instants (renders three pictures)",
    )
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.scene is None:
        parser.error("a scene is required (or --selftest)")
    if args.steps < 1:
        parser.error("--steps must be positive")
    if not args.scene.is_file():
        print(f"determinism: no scene at {args.scene}", file=sys.stderr)
        return EXIT_UNUSABLE
    if shutil.which("cargo") is None:
        print("determinism: no `cargo` on PATH", file=sys.stderr)
        return EXIT_PREREQUISITE

    out = args.out or (
        Path(os.environ.get("CARGO_TARGET_DIR") or (ROOT / "target"))
        / "determinism"
        / args.scene.stem
    )
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    binary = ["cargo", "run", "--quiet", "--offline", "--locked", "--package", "midori-cli", "--"]
    try:
        first = run_once(binary, args.scene.resolve(), args.steps, out / "first.csv")
        second = run_once(binary, args.scene.resolve(), args.steps, out / "second.csv")
        with tempfile.TemporaryDirectory(prefix="determinism-") as scratch:
            altered = perturb(args.scene.resolve(), Path(scratch) / "changed")
            changed = run_once(binary, altered, args.steps, out / "changed.csv")
        # The floor the scene declares — and no floor at all when it declares
        # none, in which case no rest is checked and the report says so.
        floor = floor_of(args.scene.resolve())
        # The lane's own expectation, said out loud: a scene it is asked to check
        # is a scene whose bodies are meant to land. (An independent review
        # deleted the floor and this lane still passed; the tool cannot know the
        # author's intent, so the author says it.)
        if floor is None and not args.no_expect_rest:
            raise Failed(
                "this scene declares no floor (a `physics.body` with `mass = 0`), so its bodies "
                "fall for ever: pass --no-expect-rest if that is what it means to do"
            )
        wrong = check(first, second, changed, args.steps, floor)
    except (Failed, subprocess.TimeoutExpired) as error:
        print(f"determinism: {error}", file=sys.stderr)
        return EXIT_FAILED

    a_hash, a_size = digest(first)
    lines = [
        f"# {args.scene.name}: the same {args.steps} steps, twice",
        "",
        f"`midori physics --steps {args.steps}` run twice from a clean start, no renderer and no",
        f"display, {len(read_trace(first))} nodes, {a_size} bytes each.",
        "",
        f"- first  run: `{a_hash}`",
        f"- second run: `{digest(second)[0]}`",
        f"- a scene with a changed gravity: `{digest(changed)[0][:32]}…` — different, as it must be",
        "",
        "The two traces are byte-identical, every step from 0 to "
        f"{args.steps} is present for every node in order, and "
        + (
            f"nothing fell through the floor (its top, read from the scene, is y = {floor[0]:g}) "
            "and what lands rests on it."
            if floor is not None
            else "this scene declares no floor, so no rest is checked — said out loud rather "
            "than passed silently."
        ),
    ]
    if wrong:
        lines += ["", "## What did not hold", ""] + [f"- {line}" for line in wrong]
    (out / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    for line in wrong:
        print(f"✗ {line}", file=sys.stderr)
    if wrong:
        return EXIT_FAILED
    print(f"✓ {args.steps} steps twice, byte-identical: {a_hash[:16]}… ({a_size} B)", file=sys.stderr)
    print("✓ a changed scene disagrees, so the comparison is not vacuous", file=sys.stderr)
    if args.moments:
        try:
            if "model.gltf" not in args.scene.read_text(encoding="utf-8"):
                raise Failed(
                    f"{args.scene} has nothing to draw (no `model.gltf`): a sheet of "
                    "instants would be three pictures of an empty stage"
                )
            sheet = moments(binary, args.scene.resolve(), out, args.steps_timeout)
        except (Failed, OSError) as error:
            print(f"✗ the moments sheet: {error}", file=sys.stderr)
            return EXIT_FAILED
        print(f"✓ three labelled instants: {sheet}", file=sys.stderr)
    print(f"determinism: {out / 'report.md'}", file=sys.stderr)
    return 0


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    with tempfile.TemporaryDirectory(prefix="determinism-selftest-") as scratch:
        root = Path(scratch)
        good = "step,node,x,y,z\n0,ball,0.0,5.0,0.0\n1,ball,0.0,4.9,0.0\n2,ball,0.0,4.7,0.0\n"
        (root / "a.csv").write_text(good, encoding="utf-8")
        (root / "b.csv").write_text(good, encoding="utf-8")
        (root / "c.csv").write_text(
            good.replace("4.9", "4.8"), encoding="utf-8"
        )
        expect(check(root / "a.csv", root / "b.csv", root / "c.csv", 2, None) == [], "a good run holds")
        # A run that differs is caught, and the message says so.
        (root / "d.csv").write_text(good.replace("4.7", "4.6"), encoding="utf-8")
        wrong = check(root / "a.csv", root / "d.csv", root / "c.csv", 2, None)
        expect(any("the two runs differ" in line for line in wrong), f"a difference is caught: {wrong}")
        # A negative control that did not change is not a control.
        wrong = check(root / "a.csv", root / "b.csv", root / "a.csv", 2, None)
        expect(any("not comparing anything" in line for line in wrong), f"a vacuous control is caught: {wrong}")
        # A missing step is caught.
        short = "step,node,x,y,z\n0,ball,0.0,5.0,0.0\n2,ball,0.0,4.7,0.0\n"
        (root / "e.csv").write_text(short, encoding="utf-8")
        wrong = check(root / "e.csv", root / "e.csv", root / "c.csv", 2, None)
        expect(any("not 0..2 in order" in line for line in wrong), f"a missing step is caught: {wrong}")
        # A body through the floor is caught.
        # The review's experiment: a body raised far above the floor, falling for
        # the whole trace, never landing. It used to pass.
        high = root / "high.csv"
        high.write_text(
            "step,node,x,y,z\n"
            + "".join(f"{step},ball,0.0,{200000.0 - step * 5.867:.3f},0.0\n" for step in range(14)),
            encoding="utf-8",
        )
        wrong = check(high, high, root / "c.csv", 13, (0.0, 0.5, "floor"))
        expect(
            any("still moving at the end" in line for line in wrong),
            f"a body that never lands is caught: {wrong}",
        )

        # A body that sits *below* a declared floor is caught. (The fixture with
        # the body at 5.0 and 4.9 is a body resting on a floor whose top is 5 —
        # that one is correct, and asserting it stays quiet is the other half.)
        sunk = root / "sunk.csv"
        sunk.write_text(
            "step,node,x,y,z\n" + "".join(f"{step},ball,0.0,3.0,0.0\n" for step in range(3)),
            encoding="utf-8",
        )
        wrong = check(sunk, sunk, root / "c.csv", 2, (5.0, 0.5, "floor"))
        expect(any("through the floor" in line for line in wrong), f"a body under the floor is caught: {wrong}")
        # The old fixture's body moves (5.0 → 4.9 → 4.7), which the rest check
        # now refuses: the lane is asked about scenes whose bodies land. A body
        # that is still moving is caught by name, and one at rest on the floor
        # is not.
        wrong = check(root / "a.csv", root / "b.csv", root / "c.csv", 2, (4.6, 0.9, "floor"))
        expect(
            any("still moving at the end" in line for line in wrong),
            f"a body still in motion is caught: {wrong}",
        )
        # A file without the header is not a trace.
        (root / "f.csv").write_text("0,ball,0.0,5.0,0.0\n", encoding="utf-8")
        wrong = check(root / "f.csv", root / "b.csv", root / "c.csv", 2, None)
        expect(any("does not start with the header" in line for line in wrong), f"a headerless file is caught: {wrong}")
        # The floor is read from the scene, not guessed: the review's experiment
        # (delete the floor, run thirty steps) used to pass.
        grounded = root / "grounded"
        grounded.mkdir()
        scene = grounded / "scene.toml"
        scene.write_text(
            "schema = 1\nid = \"s\"\n\n[[nodes]]\nid = \"floor\"\nkind = \"physics.body\"\n"
            "[nodes.transform]\ny = -0.5\n[nodes.config]\nhalf_extents = [10.0, 0.5, 10.0]\nmass = 0.0\n",
            encoding="utf-8",
        )
        expect(floor_of(scene) == (0.0, 0.5, "floor"), f"the floor's top and half height: {floor_of(scene)}")
        # A scene with no fixed body has no floor, and the check says so rather
        # than inventing a height.
        floating = root / "floating"
        floating.mkdir()
        no_floor = floating / "scene.toml"
        no_floor.write_text(
            "schema = 1\nid = \"s\"\n\n[[nodes]]\nid = \"ball\"\nkind = \"physics.body\"\n"
            "[nodes.config]\nshape = \"ball\"\n",
            encoding="utf-8",
        )
        expect(floor_of(no_floor) is None, "no fixed body, no floor")
        # A body that comes to rest somewhere else is caught.
        resting = root / "resting.csv"
        resting.write_text(
            "step,node,x,y,z\n"
            # Constant, and nowhere near the floor: a body that stopped in
            # mid-air. (Constant at -4 would be *through* the floor, which is the
            # other check.)
            + "".join(f"{step},ball,0.0,10.0,0.0\n" for step in range(14)),
            encoding="utf-8",
        )
        wrong = check(resting, resting, root / "c.csv", 13, floor=(0.0, 0.5, "floor"))
        expect(
            any("is not on the floor" in line for line in wrong),
            f"a body resting in mid-air is caught: {wrong}",
        )
        # And a body that lands where the floor is passes.
        landed = root / "landed.csv"
        landed.write_text(
            "step,node,x,y,z\n" + "".join(f"{step},ball,0.0,0.5,0.0\n" for step in range(14)),
            encoding="utf-8",
        )
        expect(check(landed, landed, root / "c.csv", 13, floor=(0.0, 0.5, "floor")) == [], "and one that lands")
        # A body that falls for ever is caught under a floor that exists.
        falling = root / "falling.csv"
        falling.write_text(
            "step,node,x,y,z\n"
            + "".join(f"{step},ball,0.0,{-float(step):.1f},0.0\n" for step in range(14)),
            encoding="utf-8",
        )
        wrong = check(falling, falling, root / "c.csv", 13, floor=(0.0, 0.5, "floor"))
        expect(
            any("through the floor" in line for line in wrong),
            f"free fall through a declared floor is caught: {wrong}",
        )

        # The perturbation changes exactly one number.
        scene = root / "scene.toml"
        scene.write_text(
            "schema = 1\nid = \"s\"\n[[nodes]]\nid = \"w\"\nkind = \"physics.world\"\n[nodes.config]\ngravity = [0.0, -9.81, 0.0]\n",
            encoding="utf-8",
        )
        altered = perturb(scene, root / "altered")
        expect("-9.0" in altered.read_text(encoding="utf-8"), "the control changes the gravity")
        expect(scene.read_text(encoding="utf-8").count("-9.81") == 1, "and not the original")

    # `run_once` fails closed: a process that exits non-zero, or one that never
    # wrote a trace, must be an error — not a run whose (missing) output is
    # compared. Deleting either guard left this selftest green (measured by a
    # sweep), which would let a broken binary read as "identical traces".
    #
    # The *real* `run_once` is driven with a stand-in binary that cannot run
    # `physics` (python has no such file): the guard that raises is the one
    # under test, not a copy of it.
    with tempfile.TemporaryDirectory(prefix="determinism-fail-") as scratch:
        root = Path(scratch)
        try:
            run_once([sys.executable], Path("unused.toml"), 1, root / "t.csv")
            raise AssertionError("a binary that cannot run `physics` must be an error")
        except Failed as error:
            expect(
                "exited" in str(error),
                f"a non-zero run is reported as an error: {error}",
            )
        # A run that exits zero but writes no trace is an error too — otherwise
        # the comparison reads a missing file as "no difference".
        try:
            run_once([sys.executable, "-c", "pass"], Path("unused.toml"), 1, root / "never.csv")
            raise AssertionError("a run that wrote no trace must be an error")
        except Failed as error:
            expect(
                "wrote no trace" in str(error),
                f"a zero run with no output is reported: {error}",
            )

    print(f"determinism selftest: {checks} assertions passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
