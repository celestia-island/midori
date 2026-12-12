#!/usr/bin/env python3
"""check-still — assert what a rendered scene still must contain, pixel by pixel.

The scene is rendered by the real `midori run --screenshot` binary (under Xvfb
with a software Vulkan driver where there is no display). This tool then reads
the PNG and checks it against a *still spec*: a small TOML file next to the
scene holding the expectations.

    python3 tools/check_still.py scenes/shapes.still.toml out/shapes.png
    python3 tools/check_still.py --selftest

A still spec:

    size = [960, 540]              # the image must be exactly this large

    [[samples]]                    # one pixel must be (close to) one color
    name = "marker"                #   …named, so a failure says what is missing
    at = [360, 230]
    color = "#f78166"

    [[counts]]                     # a color must cover at least N pixels
    name = "label glyphs"
    color = "#e6edf3"
    at_least = 300

`name` is optional; `at`, `color` and `at_least` are not. Colors are compared
in sRGB with a per-channel tolerance (default 6 of 255): rasterization, text
anti-aliasing and the sRGB round trip through the framebuffer move a channel
by a unit or two, and a tighter bound would be noise.

Exit codes: 0 every expectation holds / 1 at least one fails / 2 the image or
the spec could not be used — unreadable, not shaped like a spec, or stating
no expectation at all (a spec that checks nothing would pass everything). Nothing
here renders anything: a still that was not produced by the engine cannot pass
by construction.
"""

from __future__ import annotations

import argparse
import sys
import tempfile
import tomllib
from pathlib import Path

try:
    from PIL import Image
except ImportError:  # pragma: no cover — the tool is unusable without it
    print("check-still: Pillow is required (python3 -m pip install Pillow)", file=sys.stderr)
    raise SystemExit(2) from None

EXIT_FAILED = 1
EXIT_UNUSABLE = 2


class Unusable(Exception):
    """The spec or the image cannot be used. The message says why."""


def rgb(hex_color: str) -> tuple[int, int, int]:
    """`#rrggbb` as a triple; anything else is not a color this tool takes."""
    text = hex_color.strip().lstrip("#")
    if len(text) != 6 or any(c not in "0123456789abcdefABCDEF" for c in text):
        raise ValueError(f"`{hex_color}` is not a #rrggbb color")
    return tuple(int(text[i : i + 2], 16) for i in (0, 2, 4))


def close(actual: tuple[int, ...], expected: tuple[int, int, int], tolerance: int) -> bool:
    return all(abs(a - e) <= tolerance for a, e in zip(actual[:3], expected, strict=True))


def table(value: object, where: str) -> dict:
    if not isinstance(value, dict):
        raise Unusable(f"{where} must be a table, not {type(value).__name__}")
    return value


def whole(value: object, where: str, minimum: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < minimum:
        raise Unusable(f"{where} must be an integer ≥ {minimum}, not {value!r}")
    return value


def pair(value: object, where: str, minimum: int) -> tuple[int, int]:
    if not isinstance(value, list) or len(value) != 2:
        raise Unusable(f"{where} must be exactly two numbers, not {value!r}")
    return (whole(value[0], f"{where}[0]", minimum), whole(value[1], f"{where}[1]", minimum))


def required(entry: dict, key: str, where: str) -> object:
    if key not in entry:
        raise Unusable(f"{where} has no `{key}`")
    return entry[key]


def named(entry: dict, default: str) -> str:
    name = entry.get("name", default)
    if not isinstance(name, str) or not name.strip():
        raise Unusable(f"`name` must be a non-empty string, not {name!r}")
    return name


def entries(spec: dict, key: str) -> list[dict]:
    value = spec.get(key, [])
    if not isinstance(value, list):
        raise Unusable(f"`{key}` must be an array of tables (`[[{key}]]`), not {type(value).__name__}")
    return value


def hex_color(value: object, where: str) -> tuple[int, int, int]:
    if not isinstance(value, str):
        raise Unusable(f"{where} must be a string, not {value!r}")
    try:
        return rgb(value)
    except ValueError as error:
        raise Unusable(f"{where}: {error}") from error


class Expectation:
    """One checked line of a spec."""

    def __init__(self, name: str, holds: bool, detail: str) -> None:
        self.name = name
        self.holds = holds
        self.detail = detail


def load_spec(path: Path) -> dict:
    """Reads a still spec and checks that it is shaped like one."""
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as error:
        raise Unusable(f"cannot read the still spec {path}: {error}") from error
    try:
        spec = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise Unusable(f"{path} is not valid TOML: {error}") from error

    # `at` says which moment of an animated scene the still is of; it is the
    # rendering tool's to read, and the picture is checked the same way either
    # way.
    # `views` says how many pictures the render wrote; each is checked with the
    # same expectations, and the tool that renders is the one that knows how the
    # names go.
    known = {"size", "samples", "counts", "at", "views"}
    for key in spec:
        if key not in known:
            raise Unusable(f"{path}: `{key}` is not something a still spec can say")
    if "size" in spec:
        pair(spec["size"], "`size`", 1)
    if spec.get("at") is not None:
        at = spec["at"]
        if not isinstance(at, (int, float)) or at < 0:
            raise Unusable(f"{path}: `at` must be zero or more seconds, not {at!r}")
    for index, entry in enumerate(entries(spec, "samples")):
        where = f"`[[samples]]` #{index + 1}"
        entry = table(entry, where)
        named(entry, "sample")
        pair(required(entry, "at", where), f"{where} `at`", 0)
        hex_color(required(entry, "color", where), f"{where} `color`")
    for index, entry in enumerate(entries(spec, "counts")):
        where = f"`[[counts]]` #{index + 1}"
        entry = table(entry, where)
        named(entry, "count")
        hex_color(required(entry, "color", where), f"{where} `color`")
        at_least = whole(required(entry, "at_least", where), f"{where} `at_least`", 0)
        if entry.get("at_most") is not None:
            at_most = whole(entry["at_most"], f"{where} `at_most`", 0)
            if at_most < at_least:
                raise Unusable(
                    f"{where} `at_most` ({at_most}) is below `at_least` ({at_least}): "
                    "no count can satisfy both"
                )
    if not entries(spec, "samples") and not entries(spec, "counts"):
        # `size` alone says nothing about what the scene drew.
        raise Unusable(f"{path} states no expectation: no `[[samples]]` and no `[[counts]]`")
    return spec


def load_image(path: Path) -> Image.Image:
    try:
        with Image.open(path) as opened:
            return opened.convert("RGB")
    except OSError as error:
        raise Unusable(f"cannot read the image {path}: {error}") from error


def flattened(image: Image.Image) -> list[tuple[int, ...]]:
    """Every pixel of `image`, as (r, g, b) tuples.

    Pillow 14 retires `getdata()` for `get_flattened_data()`; use whichever
    this Pillow has, so the check runs on both without a deprecation warning.
    """
    newer = getattr(image, "get_flattened_data", None)
    if newer is not None:
        return list(newer())
    return list(image.getdata())  # type: ignore[deprecated]


def check(spec: dict, image: Image.Image, tolerance: int) -> list[Expectation]:
    """Checks `image` against a spec that [`load_spec`] has accepted."""
    pixels: list[tuple[int, ...]] | None = None
    results: list[Expectation] = []

    if "size" in spec:
        want = (spec["size"][0], spec["size"][1])
        results.append(
            Expectation(
                "size",
                image.size == want,
                f"image is {image.width}x{image.height}, expected {want[0]}x{want[1]}",
            )
        )

    for entry in entries(spec, "samples"):
        name = named(entry, f"sample at {entry['at']}")
        x, y = entry["at"]
        expected = rgb(entry["color"])
        if not (0 <= x < image.width and 0 <= y < image.height):
            results.append(
                Expectation(name, False, f"({x}, {y}) is outside a {image.width}x{image.height} image")
            )
            continue
        actual = image.getpixel((x, y))
        holds = close(actual, expected, tolerance)
        shown = f"#{actual[0]:02x}{actual[1]:02x}{actual[2]:02x}"
        results.append(
            Expectation(
                name,
                holds,
                "as expected"
                if holds
                else f"at ({x}, {y}) is {shown}, expected {entry['color']} (tolerance {tolerance})",
            )
        )

    for entry in entries(spec, "counts"):
        name = named(entry, f"count of {entry['color']}")
        expected = rgb(entry["color"])
        if pixels is None:
            pixels = flattened(image)
        found = sum(1 for pixel in pixels if close(pixel, expected, tolerance))
        at_least = entry["at_least"]
        at_most = entry.get("at_most")
        too_many = at_most is not None and found > at_most
        ok = found >= at_least and not too_many
        if found < at_least:
            detail = f"expected at least {at_least}"
        elif too_many:
            detail = f"expected at most {at_most}"
        elif at_most is not None:
            detail = f"between {at_least} and {at_most}"
        else:
            detail = f"at least {at_least}"
        results.append(Expectation(name, ok, f"{found} pixels, {detail}"))
    return results


def run(spec_path: Path, image_path: Path, tolerance: int, out=sys.stdout) -> int:
    """The whole check. Prints what failed and a count; returns the exit code."""
    try:
        if not 0 <= tolerance <= 255:
            raise Unusable(f"--tolerance must be in 0..255, not {tolerance}")
        spec = load_spec(spec_path)
        image = load_image(image_path)
    except Unusable as error:
        print(f"check-still: {error}", file=out)
        return EXIT_UNUSABLE
    results = check(spec, image, tolerance)
    for result in results:
        if not result.holds:
            print(f"✗ {result.name}: {result.detail}", file=out)
    failed = sum(1 for result in results if not result.holds)
    print(f"{len(results) - failed} passed, {failed} failed ({image_path})", file=out)
    return EXIT_FAILED if failed else 0


def selftest() -> int:
    """Exercises the checker on images it builds itself, in both directions."""
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    def write(directory: Path, name: str, text: str) -> Path:
        path = directory / name
        path.write_text(text, encoding="utf-8")
        return path

    with tempfile.TemporaryDirectory(prefix="check-still-selftest-") as scratch:
        directory = Path(scratch)
        image_path = directory / "still.png"
        image = Image.new("RGB", (8, 6), (11, 16, 32))
        image.putpixel((3, 2), (247, 129, 102))
        # One channel off by five: inside the default tolerance of six.
        image.putpixel((6, 4), (252, 134, 107))
        image.save(image_path)

        good_spec = write(
            directory,
            "good.toml",
            'size = [8, 6]\n\n[[samples]]\nat = [3, 2]\ncolor = "#f78166"\n\n'
            '[[samples]]\nname = "nearby"\nat = [6, 4]\ncolor = "#f78166"\n\n'
            '[[counts]]\nname = "background"\ncolor = "#0b1020"\nat_least = 40\n',
        )
        expect(run(good_spec, image_path, 6, out=_Devnull()) == 0, "a correct still passes")
        # Teeth, in each direction an expectation can fail.
        wrong_color = write(directory, "wrong.toml", good_spec.read_text(encoding="utf-8").replace('"#f78166"', '"#58a6ff"', 1))
        expect(run(wrong_color, image_path, 6, out=_Devnull()) == EXIT_FAILED, "a wrong color fails")
        too_few = write(directory, "few.toml", good_spec.read_text(encoding="utf-8").replace("at_least = 40", "at_least = 49"))
        expect(run(too_few, image_path, 6, out=_Devnull()) == EXIT_FAILED, "too few pixels fail")
        wrong_size = write(directory, "size.toml", good_spec.read_text(encoding="utf-8").replace("size = [8, 6]", "size = [9, 6]"))
        expect(run(wrong_size, image_path, 6, out=_Devnull()) == EXIT_FAILED, "a wrong size fails")
        # An upper bound is optional, and when given it bites: the same count
        # that passes "at least 40" fails "at most 39". It exists because a
        # still with only a lower bound cannot say "the document's number was
        # ignored" — a scene that rendered the smaller model still cleared it.
        banded = write(
            directory,
            "banded.toml",
            good_spec.read_text(encoding="utf-8").replace(
                "at_least = 40", "at_least = 40\nat_most = 47"
            ),
        )
        expect(run(banded, image_path, 6, out=_Devnull()) == 0, "a count inside the band passes")
        # The image holds 48 background pixels; a band that leaves room below
        # it but not above it is what "too many" looks like.
        too_many = write(
            directory,
            "many.toml",
            good_spec.read_text(encoding="utf-8").replace(
                "at_least = 40", "at_least = 1\nat_most = 39"
            ),
        )
        expect(run(too_many, image_path, 6, out=_Devnull()) == EXIT_FAILED, "too many pixels fail")
        log = _Capture()
        expect(run(too_many, image_path, 6, out=log) == EXIT_FAILED, "captured too-many run")
        expect("expected at most 39" in log.text, f"the failure names the bound: {log.text}")
        # A pass prints only the count — failures are what get named (that is
        # this tool's contract) — so the band's wording is checked on a
        # failure that fell below the floor while a ceiling was also stated.
        low_in_band = write(
            directory,
            "low.toml",
            good_spec.read_text(encoding="utf-8").replace("at_least = 40", "at_least = 60\nat_most = 70"),
        )
        log = _Capture()
        expect(run(low_in_band, image_path, 6, out=log) == EXIT_FAILED, "captured below-floor run")
        expect("expected at least 60" in log.text, f"the floor is named even with a ceiling: {log.text}")
        tight = run(good_spec, image_path, 4, out=_Devnull())
        expect(tight == EXIT_FAILED, "a tolerance of four sees the five-off pixel")
        # The failure line names what is missing and what was found instead.
        log = _Capture()
        expect(run(wrong_color, image_path, 6, out=log) == EXIT_FAILED, "captured run")
        expect(
            log.text.startswith("✗ sample at [3, 2]: at (3, 2) is #f78166, expected #58a6ff"),
            log.text,
        )

        # A spec that cannot be used is exit 2 and says which line is wrong —
        # never a traceback, and never "failed".
        for name, body, complaint in [
            ("no-at", '[[samples]]\ncolor = "#ffffff"\n', "has no `at`"),
            ("no-color", '[[samples]]\nat = [1, 1]\n', "has no `color`"),
            ("no-least", '[[counts]]\ncolor = "#ffffff"\n', "has no `at_least`"),
            ("bad-size", 'size = [8]\n', "exactly two numbers"),
            ("bad-size-type", 'size = "8x6"\n', "exactly two numbers"),
            ("bad-point", '[[samples]]\nat = [1, 1, 1]\ncolor = "#ffffff"\n', "exactly two numbers"),
            ("bad-coord", '[[samples]]\nat = [-1, 1]\ncolor = "#ffffff"\n', "≥ 0"),
            ("bad-color", '[[samples]]\nat = [1, 1]\ncolor = "red"\n', "not a #rrggbb color"),
            ("bad-least", '[[counts]]\ncolor = "#ffffff"\nat_least = -1\n', "≥ 0"),
            ("bad-most", '[[counts]]\ncolor = "#ffffff"\nat_least = 1\nat_most = -1\n', "≥ 0"),
            ("empty-band", '[[counts]]\ncolor = "#ffffff"\nat_least = 5\nat_most = 4\n', "below `at_least`"),
            ("not-a-table", 'samples = 3\n', "array of tables"),
            ("unknown-key", 'brightness = 1\n', "not something a still spec can say"),
            ("bad-toml", "[[samples]\n", "not valid TOML"),
            ("empty-name", '[[samples]]\nname = ""\nat = [1, 1]\ncolor = "#ffffff"\n', "non-empty string"),
            ("says-nothing", "", "states no expectation"),
            ("size-only", "size = [8, 6]\n", "states no expectation"),
            ("no-expectations", 'size = [8, 6]\nsamples = []\ncounts = []\n', "states no expectation"),
        ]:
            log = _Capture()
            path = write(directory, f"{name}.toml", body)
            expect(run(path, image_path, 6, out=log) == EXIT_UNUSABLE, f"{name} is exit 2")
            expect(complaint in log.text and "Traceback" not in log.text, f"{name}: {log.text}")
        expect(run(directory / "missing.toml", image_path, 6, out=_Devnull()) == EXIT_UNUSABLE, "missing spec")
        # A tolerance that makes every comparison vacuous is not a tolerance.
        for tolerance in (256, -1, 3000):
            expect(run(good_spec, image_path, tolerance, out=_Devnull()) == EXIT_UNUSABLE, f"tolerance {tolerance}")
        expect(run(good_spec, directory / "missing.png", 6, out=_Devnull()) == EXIT_UNUSABLE, "missing image")

        # A sample outside the image is a failed expectation, not a crash.
        outside = write(directory, "outside.toml", '[[samples]]\nat = [99, 1]\ncolor = "#ffffff"\n')
        expect(run(outside, image_path, 6, out=_Devnull()) == EXIT_FAILED, "outside the image fails")

    print(f"check-still selftest: {checks} assertions passed")
    return 0


class _Devnull:
    def write(self, _text: str) -> None:
        return None


class _Capture:
    def __init__(self) -> None:
        self.text = ""

    def write(self, text: str) -> None:
        self.text += text


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("spec", type=Path, nargs="?", help="the still spec (TOML)")
    parser.add_argument("image", type=Path, nargs="?", help="the rendered PNG")
    parser.add_argument(
        "--tolerance", type=int, default=6, help="per-channel tolerance in 0..255 (default: 6)"
    )
    parser.add_argument("--selftest", action="store_true", help="check the checker, then exit")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.spec is None or args.image is None:
        parser.error("a still spec and an image are required (or --selftest)")
    if not 0 <= args.tolerance <= 255:
        print("check-still: --tolerance must be in 0..255", file=sys.stderr)
        return EXIT_UNUSABLE
    return run(args.spec, args.image, args.tolerance)


if __name__ == "__main__":
    raise SystemExit(main())
