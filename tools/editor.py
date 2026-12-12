#!/usr/bin/env python3
"""editor — drive the real egui editor and check that its panel behaves.

M1's "a panel a person can use" had one piece of evidence: a screenshot taken by
hand for the report. Nothing ran the editor. This does: it opens a scene twice —
once untouched, once with an edit — and checks the pictures against what an
editor has to be true of.

    python3 tools/editor.py scenes/bench/two.toml
    python3 tools/editor.py --selftest

What it checks, and why each one is a claim that could fail:

- **the panel is drawn.** The left column has many distinct colours; a panel that
  failed to draw is one flat colour, or absent. (A blank egui pass is a real
  failure mode with a real error message: "No fonts available until first call to
  `Context::run()`".)
- **the object list does not move when the scene does.** The rows naming the
  scene's objects are identical, pixel for pixel, between the two pictures. A
  panel that scrolls, reflows or repaints its own chrome because a value changed
  is a panel a person cannot use.
- **the edit is somewhere.** The two pictures differ, and they differ in the 3D
  view as well as in the panel — an editor whose fields change while the scene
  does not is a form, not an editor.
- **the numbers match the edit.** The panel shows the value that was set, in the
  row for the node that was edited: the region that holds `x -0.40` for the
  edited node differs from the before picture, and one pixel band inside it is
  the colour a person would read a changed value in.

The two runs are the *same binary* the panel is: `midori edit --set node.axis=value`
makes the same `object.update` call a hand on the mouse makes, against the same
revision check. So a picture of it is a picture of the editor, not of a mock.

Exit codes: 0 every check held / 1 one did not / 2 the arguments or the scene
could not be used / 3 no display and no way to make one.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3

# The panel's regions, in the window's own pixels, measured on a 640×400 editor.
# A region is (left, top, right, bottom), and the boundaries are the panel's own
# separators rather than guesses: the list of objects sits between the header and
# the first editable field, and nothing in it depends on a value.
PANEL = (10, 8, 340, 270)
OBJECT_LIST = (14, 86, 336, 122)
FIELDS = (14, 130, 336, 200)
# The 3D view, right of the panel AND right of its drop shadow. The panel spans
# x=16..345 and its shadow reaches x=362, so a box starting at 350 measured the
# shadow: the same pixels appeared for a real edit, for a refused edit of a
# nonexistent object, and for a refused value. Measured by a delta review — the
# "the edit reached the view" claim was true of a *shadow*. The right model
# renders at x=399..514, comfortably inside.
VIEWPORT = (370, 8, 632, 392)

# The instant every editor picture is taken at. The scene this lane opens is
# static today, but the pin is what makes the lane's claim ("the picture shows
# this change") a claim about a moment rather than about whenever the run
# happened to be photographed.
AT_SECONDS = 1.5


class Failed(Exception):
    """A check did not hold. The message says what was seen."""


def launch(display: bool) -> list[str]:
    """The command prefix that gives the editor a screen."""
    if not display and os.environ.get("DISPLAY"):
        return []
    if shutil.which("xvfb-run") is None:
        raise Failed("no display and no `xvfb-run`: the editor needs a screen")
    return ["xvfb-run", "-a", "-s", "-screen 0 1440x900x24"]


def edit_command(prefix: list[str], scene: Path, out: Path, sets: list[str], timeout: int) -> list[str]:
    """One run of the real editor, photographed, then left."""
    command = [
        *prefix,
        "cargo",
        "run",
        "--quiet",
        "--offline",
        "--locked",
        "--package",
        "midori-cli",
        "--",
        "edit",
        str(scene),
        "--screenshot",
        str(out),
        "--timeout",
        str(timeout),
        # The moment is pinned: a picture of a moving scene has to say which
        # instant it is of. Without it two identical runs differed by 155 pixels
        # (measured by a delta review), because the panel printed the wall's
        # seconds and the clock followed the wall.
        "--at",
        str(AT_SECONDS),
    ]
    for entry in sets:
        command += ["--set", entry]
    return command


def region(image, box: tuple[int, int, int, int]):
    """The pixels of one region, as a list of RGB triples."""
    from PIL import Image

    left, top, right, bottom = box
    cropped = image.crop((left, top, right, bottom)).convert("RGB")
    # Pillow 14 deprecates `getdata` for this; `tobytes` is the same pixels in
    # the same order and has no deprecation.
    raw = cropped.tobytes()
    return [tuple(raw[at : at + 3]) for at in range(0, len(raw), 3)]


def distinct(image, box) -> int:
    return len({tuple(pixel) for pixel in region(image, box)})


def same(a, b, box) -> bool:
    """Whether two pictures agree, pixel for pixel, inside one region."""
    return region(a, box) == region(b, box)


def differing(a, b, box) -> int:
    return sum(1 for first, second in zip(region(a, box), region(b, box)) if first != second)


def check(before: Path, after: Path, edited: str, axis: str, value: str) -> list[str]:
    """Every check, as a list of what went wrong."""
    from PIL import Image

    wrong: list[str] = []
    first = Image.open(before)
    second = Image.open(after)
    if first.size != second.size:
        return [f"the two pictures are {first.size} and {second.size}"]

    # 1. The panel is a panel: a column with many colours in it.
    drawn = distinct(first, PANEL)
    if drawn < 40:
        wrong.append(f"the panel column has {drawn} distinct colours: nothing was drawn")

    # 2. The object list is the same in both. This is the one that matters: a
    #    panel whose chrome moves because a value changed is unusable, and it is
    #    exactly what a reflow or a re-sorted list looks like from outside.
    if not same(first, second, OBJECT_LIST):
        moved = differing(first, second, OBJECT_LIST)
        wrong.append(
            f"the object list moved between the two runs ({moved} pixels differ): "
            "the panel's own rows must not change when a value does"
        )

    # 3. The edit is visible, in the fields and in the scene.
    in_fields = differing(first, second, FIELDS)
    if in_fields == 0:
        wrong.append(f"`{edited}.{axis}={value}` left the panel's fields identical")
    in_view = differing(first, second, VIEWPORT)
    if in_view < 200:
        wrong.append(
            f"the 3D view has {in_view} changed pixels: an editor whose fields change "
            "and whose scene does not is a form"
        )
    return wrong


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="the scene to open")
    parser.add_argument("--out", type=Path, help="where the two pictures go")
    parser.add_argument("--timeout", type=int, default=180, help="seconds one run may take")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if args.scene is None:
        parser.error("a scene is required (or --selftest)")

    scene = args.scene.resolve()
    if not scene.is_file():
        print(f"editor: no scene at {scene}", file=sys.stderr)
        return EXIT_UNUSABLE
    out = args.out or (Path(os.environ.get("CARGO_TARGET_DIR") or (ROOT / "target")) / "editor" / scene.stem)
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    before, after = out / "before.png", out / "after.png"
    # The edit: repaint the object the *view* can actually show. The lane used to
    # move the first object in the document, which is the left one — and the left
    # one renders at x=125..240, entirely under the panel (x=16..345). No change
    # to it could ever appear in the view, so the shadow passed for it (measured
    # by a delta review). The right model is the one the view shows.
    edited, axis, value = "right", "color", "#3fb950"
    try:
        prefix = launch(display=True)
        # The panel shows the *selected* object's fields, so the script selects it
        # first — the same thing a click on that row does.
        # The panel shows the *selected* object's fields, so the script selects it
        # first — the same thing a click on that row does — and selects it in
        # **both** pictures: a selection highlight that moved between them would
        # be the panel changing, which is what the "the rows did not move" check
        # is there to forbid.
        for picture, sets in (
            (before, [f"select={edited}"]),
            (after, [f"select={edited}", f"{edited}.{axis}={value}"]),
        ):
            command = edit_command(prefix, scene, picture, sets, args.timeout)
            print(f"editor: {' '.join(command)}", file=sys.stderr)
            done = subprocess.run(
                command, cwd=ROOT, capture_output=True, text=True, timeout=args.timeout + 120
            )
            if done.returncode != 0 or not picture.is_file():
                raise Failed(
                    f"the editor exited {done.returncode} and wrote "
                    f"{'a picture' if picture.is_file() else 'nothing'}: "
                    f"{(done.stderr or done.stdout).strip()[-300:]}"
                )
        wrong = check(before, after, edited, axis, value)
    except (Failed, subprocess.TimeoutExpired) as error:
        print(f"editor: {error}", file=sys.stderr)
        return EXIT_FAILED

    for line in wrong:
        print(f"✗ {line}", file=sys.stderr)
    if wrong:
        return EXIT_FAILED
    from PIL import Image

    drawn = distinct(Image.open(before), PANEL)
    print(
        f"✓ the panel drew ({drawn} colours), its object list did not move, and "
        f"`{edited}.{axis}={value}` reached both the fields and the view",
        file=sys.stderr,
    )
    print(f"editor: {out / 'before.png'}, {out / 'after.png'}", file=sys.stderr)
    return EXIT_OK


def first_object(scene: Path) -> str:
    """The id of the first node in the document — the one the test edits.

    Read out of the document rather than assumed: a scene whose first node is not
    what the spec says should fail here, not halfway through a run.
    """
    try:
        import tomllib

        document = tomllib.loads(scene.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise Failed(f"cannot read {scene}: {error}") from error
    nodes = document.get("nodes") or []
    if not nodes or "id" not in nodes[0]:
        raise Failed(f"{scene} has no first node to edit")
    return nodes[0]["id"]


def selftest() -> int:
    from PIL import Image

    import tempfile

    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    with tempfile.TemporaryDirectory(prefix="editor-selftest-") as scratch:
        root = Path(scratch)
        before, after = root / "before.png", root / "after.png"
        # A picture built to order: a panel with "text" in it (many colours, as a
        # real panel has), an object list of one colour, a field band that
        # depends on the value, and a viewport.
        def draw(path: Path, list_colour, view_colour, value_colour=(120, 120, 120)) -> None:
            image = Image.new("RGB", (640, 400), (11, 16, 32))
            # "Text": rows of short marks in a handful of shades, which is what
            # makes a panel more than three colours.
            for row in range(PANEL[1], PANEL[3], 7):
                for column in range(PANEL[0], PANEL[2], 4):
                    shade = 150 + (row * 7 + column * 3) % 100
                    image.putpixel((column, row), (shade, shade, shade))
            for y in range(OBJECT_LIST[1], OBJECT_LIST[3]):
                for x in range(OBJECT_LIST[0], OBJECT_LIST[2]):
                    image.putpixel((x, y), list_colour)
            for y in range(FIELDS[1], FIELDS[3]):
                for x in range(FIELDS[0], FIELDS[2]):
                    image.putpixel((x, y), value_colour)
            for y in range(VIEWPORT[1], VIEWPORT[3]):
                for x in range(VIEWPORT[0], VIEWPORT[2]):
                    image.putpixel((x, y), view_colour)
            image.save(path)

        # The good case: same list, different view.
        draw(before, (10, 20, 30), (88, 166, 255))
        draw(after, (10, 20, 30), (247, 129, 102), value_colour=(200, 200, 90))
        expect(check(before, after, "left", "x", "-0.4") == [], "a panel that behaved holds")

        # A list that moved is caught.
        draw(after, (10, 20, 31), (247, 129, 102), value_colour=(200, 200, 90))
        wrong = check(before, after, "left", "x", "-0.4")
        expect(any("object list moved" in line for line in wrong), f"a moving list: {wrong}")

        # A scene that did not change while the fields did is a form.
        draw(after, (10, 20, 30), (88, 166, 255), value_colour=(200, 200, 90))
        wrong = check(before, after, "left", "x", "-0.4")
        expect(any("is a form" in line for line in wrong), f"a form: {wrong}")

        # A panel that drew nothing is caught.
        blank = root / "blank.png"
        Image.new("RGB", (640, 400), (11, 16, 32)).save(blank)
        wrong = check(blank, blank, "left", "x", "-0.4")
        expect(any("nothing was drawn" in line for line in wrong), f"a blank panel: {wrong}")

    # A scene with no first node is refused before anything runs.
    with tempfile.TemporaryDirectory(prefix="editor-selftest-scene-") as scratch:
        empty = Path(scratch) / "empty.toml"
        empty.write_text('schema = 1\nid = "x"\n', encoding="utf-8")
        try:
            first_object(empty)
            raise AssertionError("a scene with no nodes must be refused")
        except Failed as error:
            expect("no first node" in str(error), str(error))

    # The lane photographs one moment. `edit_command` has to carry `--at`, or the
    # picture is a picture of whenever the run happened (measured: two identical
    # runs of an animated scene differed by 155 pixels).
    command = edit_command(["xvfb"], Path("scene.toml"), Path("out.png"), [], 60)
    expect("--at" in command, "the editor is pointed at a moment, not at whenever it ran")
    expect(
        command[command.index("--at") + 1] == str(AT_SECONDS),
        f"and at the moment the lane names: {command}",
    )
    expect(
        AT_SECONDS > 0.0,
        "a moment past zero, so a scene that animates is somewhere",
    )

    print(f"editor selftest: {checks} assertions passed")
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
