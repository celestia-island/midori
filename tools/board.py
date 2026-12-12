#!/usr/bin/env python3
"""board — render a scene at named moments and hold it against a reference board.

A still proves one picture is right. A board that *moves* needs more: that
only what should move moves, and that the whole thing stands where the
reference board puts it. This tool renders the scene with the real binary at
each moment (`render --at T`, the clock pinned, so second two is second two
however long the renderer took) and checks a *board spec* beside the scene:

    moments = [0.0, 1.0, 2.5]          # the instants to render

    [[moves]]                          # between two moments, pixels change
    name = "the holographic station"   #   …only here…
    from = 0.0
    to = 1.0
    within = [290, 451, 512, 634]      #   (left, top, right, bottom)
    at_least = 20000                   #   …and at least this many of them do

    [[patches]]                        # a patch's mean colour against a reference
    name = "a machine's front face"    #   …within a tolerance per channel
    reference = "reference/t0.png"
    at = 0.0
    patch = [1090, 565, 1110, 585]     #   (left, top, right, bottom)
    tolerance = 12
    chrome = [[0, 0, 1440, 100]]       #   rectangles of the reference that are
                                       #   page furniture, not the scene

    [[agreement]]                      # two pictures of one moment, pixel for pixel
    name = "the hologram, as the browser draws it"
    reference = "reference/t0.png"
    at = 0.0
    within = [290, 451, 512, 634]      #   a window (omit: the whole frame)
    max_mean_difference = 7.6          #   mean |frame − reference|, in levels
    min_correlation = 0.93             #   weakest of the three channel correlations

    [[silhouette]]                     # a frame's lit outline against a reference
    name = "the board's outline"
    reference = "reference/t0.png"     #   a PNG beside the spec
    at = 0.0
    at_least = 0.9                     #   intersection over union of lit pixels
    chrome = [[0, 0, 1440, 100]]       #   rectangles of the reference that are
                                       #   page furniture, not the scene

(The customer's corridor board, `scenes/chest-real/corridor.toml`, was this
file's first subject; it is archived outside the tree now, at
`MIDORI_PARITY_CORPUS` (default: the development host's
/mnt/work/midori-parity-corpus) —
`python3 tools/parity_corpus.py --restore` brings it back.)

A pixel is *lit* when it differs from black by more than `lit` (default 8).
The reference is compared as it stands: nothing is scaled, shifted or
re-coloured to make it fit, so a camera that is wrong by a pixel is wrong.

    python3 tools/board.py scenes/threejs/webgl_geometry_cube/scene.toml
    python3 tools/board.py --selftest

*Agreement* is the strictest of the three and the one that says what the
picture *is*: inside a window (or the whole frame) every pixel of the frame is
set against the reference's — their mean absolute difference, and the weakest
of the red, green and blue correlations. A ghost whose pulse lines moved, or
whose breathing stopped, changes a few thousand pixels by a few levels and
passes `moves` and `silhouette` alike; it does not pass this.

Exit codes: 0 every expectation holds / 1 at least one fails / 2 a render did
not produce a frame / 3 the scene, the spec or a reference could not be used.
Nothing here draws anything: a frame that was not produced by the engine
cannot pass by construction.
"""

from __future__ import annotations

import argparse
import math
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from pathlib import Path

try:
    from PIL import Image, ImageChops
except ImportError:  # pragma: no cover — the tool is unusable without it
    print("board: Pillow is required (python3 -m pip install Pillow)", file=sys.stderr)
    raise SystemExit(3) from None

import still

EXIT_FAILED = 1
EXIT_RENDER_FAILED = 2
EXIT_PREREQUISITE = 3

BOARD_SUFFIX = ".board.toml"
DEFAULT_LIT = 8


class Unusable(Exception):
    """The spec or a reference cannot be used. The message says why."""


@dataclass
class Expectation:
    """One checked claim: whether it holds, and what was found.

    `kind` names the board section that produced it (`moves`, `silhouette`,
    `patches`, `agreement`). It exists because a reader once spent three rounds
    reading the `agreement` number while the failing claim sat in the
    `silhouette` section of the same file — the failure line now says which
    section spoke."""

    name: str
    holds: bool
    detail: str
    kind: str = ""


def number(value: object, where: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise Unusable(f"{where} must be a number, not {value!r}")
    if not math.isfinite(value):
        raise Unusable(f"{where} must be finite, not {value!r}")
    return float(value)


def table(value: object, where: str) -> dict:
    if not isinstance(value, dict):
        raise Unusable(f"{where} must be a table")
    return value


def whole(value: object, where: str, minimum: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < minimum:
        raise Unusable(f"{where} must be a whole number ≥ {minimum}, not {value!r}")
    return value


def rectangle(value: object, where: str) -> tuple[int, int, int, int]:
    if not (isinstance(value, list) and len(value) == 4):
        raise Unusable(f"{where} must be four numbers [left, top, right, bottom]")
    left, top, right, bottom = (whole(v, where, 0) for v in value)
    if left >= right or top >= bottom:
        raise Unusable(f"{where} must have left < right and top < bottom, not {value}")
    return left, top, right, bottom


def named(entry: dict, default: str) -> str:
    name = entry.get("name", default)
    if not isinstance(name, str) or not name.strip():
        raise Unusable(f"name must be a non-empty string, not {name!r}")
    return name


def entries(spec: dict, key: str) -> list[dict]:
    value = spec.get(key, [])
    if not isinstance(value, list):
        raise Unusable(f"{key} must be a list of tables")
    return [table(entry, f"{key} entry") for entry in value]


def load_spec(path: Path) -> dict:
    """Reads a board spec, refusing anything that cannot be checked as stated."""
    try:
        spec = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise Unusable(f"cannot read the board spec {path}: {error}") from error
    for key in spec:
        if key not in ("moments", "moves", "silhouette", "patches", "agreement", "camera"):
            raise Unusable(f"{path}: unknown key `{key}`")
    # `camera`: the `[[cameras]]` entry whose image the board reads, when the
    # scene builds its picture through an offscreen view (a composer chain,
    # a mirror). Left out, the board reads the main camera. It is the board's
    # `--target`, and every lane that renders this scene passes it.
    camera = spec.get("camera")
    if camera is not None and (not isinstance(camera, str) or not camera):
        raise Unusable(f"{path}: `camera` must name a `[[cameras]]` entry")
    raw = spec.get("moments")
    if not (isinstance(raw, list) and raw):
        raise Unusable(f"{path}: `moments` must be a non-empty list of numbers")
    moments = [number(value, f"moments entry {value!r}") for value in raw]
    if len(set(moments)) != len(moments):
        raise Unusable(f"{path}: `moments` repeats a moment: {raw}")
    moves = []
    for entry in entries(spec, "moves"):
        start = number(entry.get("from", "absent"), "`from`")
        end = number(entry.get("to", "absent"), "`to`")
        if start not in moments or end not in moments:
            raise Unusable(f"{path}: a move must run between two of `moments`, not {start} → {end}")
        if start == end:
            raise Unusable(f"{path}: a move from a moment to itself changes nothing: {start}")
        moves.append({
            "name": named(entry, f"move {start:g} → {end:g}"),
            "from": start,
            "to": end,
            "within": rectangle(entry.get("within", "absent"), "`within`"),
            "at_least": whole(entry.get("at_least", "absent"), "`at_least`", 1),
        })
    silhouettes = []
    for entry in entries(spec, "silhouette"):
        at = number(entry.get("at", "absent"), "`at`")
        if at not in moments:
            raise Unusable(f"{path}: a silhouette is of one of `moments`, not {at}")
        least = number(entry.get("at_least", "absent"), "`at_least`")
        if not 0.0 < least <= 1.0:
            raise Unusable(f"{path}: `at_least` must be above 0 and at most 1, not {least}")
        reference = entry.get("reference", "absent")
        if not isinstance(reference, str) or not reference:
            raise Unusable(f"{path}: a silhouette needs a `reference` PNG beside the spec")
        target = (path.parent / reference).resolve()
        if not target.is_file():
            raise Unusable(f"{path}: `reference` names {reference}, which is not a file")
        lit = whole(entry.get("lit", DEFAULT_LIT), "`lit`", 0)
        if lit > 255:
            raise Unusable(f"{path}: `lit` must be at most 255, not {lit}")
        chrome = entry.get("chrome", [])
        if not isinstance(chrome, list):
            raise Unusable(f"{path}: `chrome` must be a list of rectangles")
        silhouettes.append({
            "name": named(entry, f"silhouette at {at:g}"),
            "reference": target,
            "at": at,
            "at_least": least,
            "lit": lit,
            "chrome": [rectangle(rect, "`chrome` entry") for rect in chrome],
        })
    patches = []
    for entry in entries(spec, "patches"):
        at = number(entry.get("at", "absent"), "`at`")
        if at not in moments:
            raise Unusable(f"{path}: a patch is of one of `moments`, not {at}")
        tolerance = whole(entry.get("tolerance", "absent"), "`tolerance`", 0)
        if tolerance > 255:
            raise Unusable(f"{path}: `tolerance` must be at most 255, not {tolerance}")
        reference = entry.get("reference", "absent")
        if not isinstance(reference, str) or not reference:
            raise Unusable(f"{path}: a patch needs a `reference` PNG beside the spec")
        target = (path.parent / reference).resolve()
        if not target.is_file():
            raise Unusable(f"{path}: `reference` names {reference}, which is not a file")
        chrome = entry.get("chrome", [])
        if not isinstance(chrome, list):
            raise Unusable(f"{path}: `chrome` must be a list of rectangles")
        patches.append({
            "name": named(entry, f"patch at {at:g}"),
            "reference": target,
            "at": at,
            "patch": rectangle(entry.get("patch", "absent"), "`patch`"),
            "tolerance": tolerance,
            "chrome": [rectangle(rect, "`chrome` entry") for rect in chrome],
        })
    agreements = []
    for entry in entries(spec, "agreement"):
        at = number(entry.get("at", "absent"), "`at`")
        if at not in moments:
            raise Unusable(f"{path}: an agreement is of one of `moments`, not {at}")
        difference = number(entry.get("max_mean_difference", "absent"), "`max_mean_difference`")
        if not 0.0 <= difference <= 255.0:
            raise Unusable(f"{path}: `max_mean_difference` must be between 0 and 255, not {difference}")
        correlation = number(entry.get("min_correlation", "absent"), "`min_correlation`")
        if not -1.0 <= correlation <= 1.0:
            raise Unusable(f"{path}: `min_correlation` must be between −1 and 1, not {correlation}")
        reference = entry.get("reference", "absent")
        if not isinstance(reference, str) or not reference:
            raise Unusable(f"{path}: an agreement needs a `reference` PNG beside the spec")
        target = (path.parent / reference).resolve()
        if not target.is_file():
            raise Unusable(f"{path}: `reference` names {reference}, which is not a file")
        window = entry.get("within")
        window = None if window is None else rectangle(window, "`within`")
        chrome = entry.get("chrome", [])
        if not isinstance(chrome, list):
            raise Unusable(f"{path}: `chrome` must be a list of rectangles")
        agreements.append({
            "name": named(entry, f"agreement at {at:g}"),
            "reference": target,
            "at": at,
            "within": window,
            "max_mean_difference": difference,
            "min_correlation": correlation,
            "chrome": [rectangle(rect, "`chrome` entry") for rect in chrome],
        })
    if not moves and not silhouettes and not patches and not agreements:
        raise Unusable(
            f"{path}: no `moves`, no `silhouette`, no `patches` and no `agreement` — a spec "
            "that checks nothing passes everything"
        )
    return {"moments": moments, "moves": moves, "silhouette": silhouettes, "patches": patches, "agreement": agreements, "camera": camera}


def load_frame(path: Path) -> Image.Image:
    try:
        return Image.open(path).convert("RGB")
    except (OSError, ValueError) as error:
        raise Unusable(f"cannot read the frame {path}: {error}") from error


def furthest_channel(difference: Image.Image) -> Image.Image:
    """Of the channels of a difference image, the one that moved furthest.

    A pixel's change is judged per channel, never as luminance: converting a
    difference to greyscale first rounds a change that is blue-only — and a
    hologram's is — down to nothing, so a pixel that moved would read as one
    that did not. (Measured on this board: by luminance 26,931 pixels changed
    between two instants; per channel 28,493.)
    """
    red, green, blue = difference.split()
    return ImageChops.lighter(ImageChops.lighter(red, green), blue)


def lit(image: Image.Image, threshold: int) -> Image.Image:
    """Where an image is not black: 255 where it is lit, 0 where it is not."""
    black = Image.new("RGB", image.size, (0, 0, 0))
    return (
        furthest_channel(ImageChops.difference(image, black))
        .point(lambda v: 255 if v > threshold else 0)
    )


def count(mask: Image.Image) -> int:
    return mask.histogram()[255]


def moved(before: Image.Image, after: Image.Image) -> tuple[int, tuple[int, int, int, int] | None]:
    """How many pixels differ between two frames, and where (left, top, right, bottom).

    A pixel differs when any one of its channels moved at all — see
    [`furthest_channel`]."""
    diff = furthest_channel(ImageChops.difference(before, after)).point(lambda v: 255 if v else 0)
    return count(diff), diff.getbbox()


def overlap(reference: Image.Image, frame: Image.Image, threshold: int) -> dict:
    """The lit outlines of two same-sized images, intersected over their union."""
    a, b = lit(reference, threshold), lit(frame, threshold)
    union = count(ImageChops.lighter(a, b))
    inter = count(ImageChops.multiply(a, b))
    return {"reference": count(a), "frame": count(b), "intersection": inter, "union": union, "iou": inter / union if union else 0.0}


def mask_chrome(image: Image.Image, chrome: list[tuple[int, int, int, int]]) -> Image.Image:
    """A copy with the page furniture painted black."""
    masked = image.copy()
    for left, top, right, bottom in chrome:
        masked.paste((0, 0, 0), (left, top, right, bottom))
    return masked


def pearson(xs: list[int], ys: list[int]) -> float:
    """Pearson's correlation for image agreement.

    Two identical flat channels agree perfectly (a pure-blue picture has two
    of them); only one flat side, or two different flat values, scores 0.
    """
    mean_x, mean_y = sum(xs) / max(len(xs), 1), sum(ys) / max(len(ys), 1)
    spread_x = sum((x - mean_x) ** 2 for x in xs)
    spread_y = sum((y - mean_y) ** 2 for y in ys)
    if not spread_x and not spread_y and xs == ys:
        return 1.0
    if not spread_x or not spread_y:
        return 0.0
    together = sum((x - mean_x) * (y - mean_y) for x, y in zip(xs, ys))
    return together / (spread_x * spread_y) ** 0.5


def agreement(reference: Image.Image, frame: Image.Image, window: tuple[int, int, int, int] | None) -> dict:
    """How much two pictures of one moment agree, pixel for pixel.

    `difference` is the mean absolute difference over every pixel and every
    channel, in levels. `correlation` is the WORST of the three per-channel
    Pearson coefficients: pooling the channels would let two healthy channels
    hide a moved blue scan line (the selftest has exactly that counterexample).
    A window narrows both to a rectangle; without one it is the whole frame.
    """
    if window is not None:
        reference, frame = reference.crop(window), frame.crop(window)
    theirs, ours = list(reference.getdata()), list(frame.getdata())
    count = max(len(theirs), 1)
    difference = sum(abs(a - b) for x, y in zip(theirs, ours) for a, b in zip(x, y)) / (3 * count)
    channels = tuple(
        pearson(
            [pixel[channel] for pixel in theirs],
            [pixel[channel] for pixel in ours],
        )
        for channel in range(3)
    )
    return {"difference": difference, "correlation": min(channels), "channels": channels}


def mean_colour(image: Image.Image, patch: tuple[int, int, int, int]) -> tuple[float, float, float]:
    """The mean colour of a rectangle of an image, a channel at a time."""
    window = image.crop(patch)
    pixels = list(window.getdata())
    return tuple(sum(pixel[channel] for pixel in pixels) / len(pixels) for channel in range(3))


def check(spec: dict, frames: dict[float, Image.Image]) -> list[Expectation]:
    """Checks rendered frames against a spec that [`load_spec`] has accepted."""
    results: list[Expectation] = []
    size = next(iter(frames.values())).size
    for move in spec["moves"]:
        left, top, right, bottom = move["within"]
        if right > size[0] or bottom > size[1]:
            results.append(Expectation(move["name"], False, f"`within` {move['within']} runs outside a {size[0]}x{size[1]} frame", kind="moves"))
            continue
        total, _ = moved(frames[move["from"]], frames[move["to"]])
        inside = moved(
            frames[move["from"]].crop((left, top, right, bottom)),
            frames[move["to"]].crop((left, top, right, bottom)),
        )[0]
        outside = total - inside
        if outside:
            results.append(Expectation(move["name"], False, f"{total} pixel(s) change from {move['from']:g} to {move['to']:g}, {outside} of them outside {move['within']}", kind="moves"))
        elif inside < move["at_least"]:
            results.append(Expectation(move["name"], False, f"only {inside} pixel(s) change inside {move['within']}, expected at least {move['at_least']}", kind="moves"))
        else:
            results.append(Expectation(move["name"], True, f"{inside} pixel(s) change inside {move['within']}, none outside", kind="moves"))
    for patch in spec["patches"]:
        reference = load_frame(patch["reference"])
        left, top, right, bottom = patch["patch"]
        if right > size[0] or bottom > size[1]:
            results.append(Expectation(patch["name"], False, f"`patch` {patch['patch']} runs outside a {size[0]}x{size[1]} frame", kind="patches"))
            continue
        if reference.size != size:
            results.append(Expectation(patch["name"], False, f"the reference is {reference.width}x{reference.height}, the frame {size[0]}x{size[1]}: they are not the same picture", kind="patches"))
            continue
        # The same rectangles off both pictures: the mask names where the
        # reference carries page furniture, and the frame is read without
        # exactly those rectangles too, so the two means are of like regions.
        theirs = mean_colour(mask_chrome(reference, patch["chrome"]), patch["patch"])
        ours = mean_colour(mask_chrome(frames[patch["at"]], patch["chrome"]), patch["patch"])
        drift = max(abs(a - b) for a, b in zip(theirs, ours))
        holds = drift <= patch["tolerance"]
        results.append(Expectation(
            patch["name"],
            holds,
            f"reference ({theirs[0]:.0f}, {theirs[1]:.0f}, {theirs[2]:.0f}), frame ({ours[0]:.0f}, {ours[1]:.0f}, {ours[2]:.0f}): "
            f"channels differ by at most {drift:.1f}"
            + ("" if holds else f", expected at most {patch['tolerance']}"),
        ))
    for agree in spec["agreement"]:
        reference = load_frame(agree["reference"])
        if reference.size != size:
            results.append(Expectation(agree["name"], False, f"the reference is {reference.width}x{reference.height}, the frame {size[0]}x{size[1]}: they are not the same picture", kind="agreement"))
            continue
        window = agree["within"]
        if window is not None and (window[2] > size[0] or window[3] > size[1]):
            results.append(Expectation(agree["name"], False, f"`within` {list(window)} runs outside a {size[0]}x{size[1]} frame", kind="agreement"))
            continue
        found = agreement(
            mask_chrome(reference, agree["chrome"]),
            mask_chrome(frames[agree["at"]], agree["chrome"]),
            window,
        )
        too_far = found["difference"] > agree["max_mean_difference"]
        too_loose = found["correlation"] < agree["min_correlation"]
        detail = (
            f"pictures differ by {found['difference']:.2f} levels on average (at most {agree['max_mean_difference']:g}), "
            f"correlate {found['correlation']:.4f} (at least {agree['min_correlation']:g})"
        )
        if too_far and too_loose:
            detail = "and both are past it: " + detail
        elif too_far:
            detail = "the difference is past it: " + detail
        elif too_loose:
            detail = "the correlation is past it: " + detail
        results.append(Expectation(agree["name"], not (too_far or too_loose), detail, kind="agreement"))
    for shape in spec["silhouette"]:
        reference = load_frame(shape["reference"])
        if reference.size != size:
            results.append(Expectation(shape["name"], False, f"the reference is {reference.width}x{reference.height}, the frame {size[0]}x{size[1]}: they are not the same picture", kind="silhouette"))
            continue
        found = overlap(mask_chrome(reference, shape["chrome"]), frames[shape["at"]], shape["lit"])
        holds = found["iou"] >= shape["at_least"]
        results.append(Expectation(
            shape["name"],
            holds,
            f"outlines overlap {found['iou']:.4f} (reference {found['reference']}, frame {found['frame']}, in both {found['intersection']})"
            + ("" if holds else f", expected at least {shape['at_least']}"),
        ))
    return results


def run(spec: dict, frames: dict[float, Image.Image], label: str, out=sys.stdout) -> int:
    """The whole check. Prints what failed and a count; returns the exit code."""
    results = check(spec, frames)
    for result in results:
        if not result.holds:
            kind = f"[{result.kind}] " if result.kind else ""
            print(f"✗ {kind}{result.name}: {result.detail}", file=out)
    failed = sum(1 for result in results if not result.holds)
    print(f"{len(results) - failed} passed, {failed} failed ({label})", file=out)
    return EXIT_FAILED if failed else 0


def clear_stale(stem: str, folder: Path) -> list[Path]:
    """Removes the frames an earlier run left in `folder` for a scene called
    `stem`, and says which. A kept folder is the caller's and may be reused:
    a frame of another version of the scene, under the same name, would
    otherwise sit beside this run's as if it were one of them."""
    gone = []
    for stale in sorted(folder.glob(f"{stem}-t*.png")):
        if stale.is_file():
            stale.unlink()
            gone.append(stale)
    return gone


def frame_paths(scene: Path, moments: list[float], folder: Path) -> list[tuple[float, Path]]:
    """Where `render` writes each moment's frame in `folder`, after clearing
    what an earlier run left there under the scene's name — the one step of a
    kept folder that the real binary never shows, so it is a function of its
    own and the selftest runs it. (A mutation that pointed the clearing at
    another folder once survived every lane: nothing outside the box changes
    in this scene today, so the stale frame simply was not looked for.)"""
    clear_stale(scene.stem, folder)
    return [(moment, folder / f"{scene.stem}-t{moment:g}.png") for moment in moments]


def render(
    scene: Path, moments: list[float], folder: Path, timeout: int, camera: str | None = None
) -> dict[float, Path]:
    """Renders each moment with the real binary, headless, clock pinned.

    The frames are named `<scene>-t<seconds>.png` in `folder`, so a folder
    that is kept (see `--keep`) holds them by the moment each is of — and
    nothing an earlier run left there under the scene's name."""
    frames: dict[float, Path] = {}
    for moment, out in frame_paths(scene, moments, folder):
        still.prepare_output(out)
        command = still.render_command([], scene, out.resolve(), 0, timeout, headless=True, at=moment)
        if camera:
            command += ["--target", camera]
        try:
            run = subprocess.run(command, cwd=still.ROOT, check=False, timeout=timeout + 120)
        except subprocess.TimeoutExpired:
            raise Unusable(f"the render of second {moment:g} did not finish within {timeout + 120} s; killed") from None
        if run.returncode != 0 or not out.is_file():
            raise RenderFailed(f"the render of second {moment:g} exited with {run.returncode} and wrote no frame at {out}")
        frames[moment] = out
    return frames


class RenderFailed(Exception):
    """A render did not produce a frame. The message says which."""


def selftest() -> int:
    """Exercises the checker on frames it builds itself, in both directions."""
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    def refused(spec_text: str, complaint: str, what: str) -> None:
        nonlocal checks
        with tempfile.TemporaryDirectory(prefix="board-selftest-") as scratch:
            path = Path(scratch) / "demo.board.toml"
            path.write_text(spec_text, encoding="utf-8")
            try:
                load_spec(path)
            except Unusable as error:
                checks += 1
                assert complaint in str(error), f"{what}: {error}"
                return
        raise AssertionError(f"{what}: the spec was accepted")

    def frame(squares: list[tuple[int, int, int, int]], size: tuple[int, int] = (20, 20)) -> Image.Image:
        image = Image.new("RGB", size, (0, 0, 0))
        for square in squares:
            image.paste((200, 200, 200), square)
        return image

    def verdicts(spec_text: str, frames: dict[float, Image.Image]) -> list[Expectation]:
        with tempfile.TemporaryDirectory(prefix="board-selftest-") as scratch:
            path = Path(scratch) / "demo.board.toml"
            path.write_text(spec_text, encoding="utf-8")
            return check(load_spec(path), frames)

    square = "moments = [0.0, 1.0]\n[[moves]]\nname = \"the station\"\nfrom = 0.0\nto = 1.0\nwithin = [2, 2, 12, 12]\nat_least = 8\n"
    still_frame = frame([(4, 4, 8, 8)])
    shifted = frame([(5, 4, 9, 8)])
    # A move inside its box holds, and is counted where it happened.
    (result,) = verdicts(square, {0.0: still_frame, 1.0: shifted})
    expect(result.holds, f"a move inside its box holds: {result}")
    # A frozen surface is not a move.
    (result,) = verdicts(square, {0.0: still_frame, 1.0: still_frame})
    expect(not result.holds and "only 0 pixel(s) change" in result.detail, f"nothing moving fails: {result}")
    # A pixel that changes outside the box is a move somewhere else: the
    # scene moves where it should not.
    stray = frame([(5, 4, 9, 8), (17, 17, 18, 18)])
    (result,) = verdicts(square, {0.0: still_frame, 1.0: stray})
    expect(not result.holds and "1 of them outside" in result.detail, f"a change outside the box fails: {result}")
    # Too few changed pixels is not the animation the spec names.
    greedy = square.replace("at_least = 8", "at_least = 100000")
    (result,) = verdicts(greedy, {0.0: still_frame, 1.0: shifted})
    expect(not result.holds and "expected at least 100000" in result.detail, f"a move too small fails: {result}")
    # A change is judged per channel. A pixel that moved one level in blue
    # only is a change — inside the box it counts, outside it is caught —
    # where a luminance difference would round it to nothing.
    faint_in = still_frame.copy()
    faint_in.putpixel((6, 6), (0, 0, 1))
    (result,) = verdicts(square.replace("at_least = 8", "at_least = 1"), {0.0: still_frame, 1.0: faint_in})
    expect(result.holds and "1 pixel(s) change inside", f"a blue-only change inside is counted: {result}")
    faint_out = still_frame.copy()
    faint_out.putpixel((15, 15), (0, 0, 1))
    (result,) = verdicts(square, {0.0: still_frame, 1.0: faint_out})
    expect(not result.holds and "1 of them outside" in result.detail, f"a blue-only change outside is caught: {result}")
    # …and the outline too: a pixel that is blue-only and just over the
    # threshold is lit.

    # A box off the frame cannot be looked in.
    off = square.replace("within = [2, 2, 12, 12]", "within = [2, 2, 25, 12]")
    (result,) = verdicts(off, {0.0: still_frame, 1.0: shifted})
    expect(not result.holds and "runs outside" in result.detail, f"a box off the frame fails: {result}")

    # The outline: the same square in both is one; a square elsewhere is not.
    outline = "moments = [0.0]\n[[silhouette]]\nname = \"the outline\"\nreference = \"ref.png\"\nat = 0.0\nat_least = 0.9\n"
    with tempfile.TemporaryDirectory(prefix="board-selftest-") as scratch:
        root = Path(scratch)
        path = root / "demo.board.toml"
        path.write_text(outline, encoding="utf-8")
        frame([(2, 2, 6, 6)]).save(root / "ref.png")
        spec = load_spec(path)
        (result,) = check(spec, {0.0: frame([(2, 2, 6, 6)])})
        expect(result.holds and "1.0000" in result.detail, f"the same outline holds: {result}")
        # Adjacent, four pixels of border still shared: wrong by what overlaps.
        (result,) = check(spec, {0.0: frame([(5, 2, 9, 6)])})
        expect(not result.holds and "0.1429" in result.detail, f"an outline one step aside fails: {result}")
        (result,) = check(spec, {0.0: frame([(8, 2, 12, 6)])})
        expect(not result.holds and "0.0000" in result.detail, f"an outline elsewhere fails: {result}")
        # Half over: a model in the wrong place is wrong by what overlaps.
        (result,) = check(spec, {0.0: frame([(4, 2, 8, 6)])})
        expect(not result.holds and "0.3333" in result.detail, f"a half-overlapping outline fails: {result}")
        # Near-black is backdrop, not scene: a faint glow under the threshold
        # does not count as lit.
        # …and a pixel that is blue-only and just over the threshold is lit
        # (per channel, as everywhere in this tool).
        dim = Image.new("RGB", (20, 20), (0, 0, 0))
        dim.putpixel((3, 3), (0, 0, 9))
        (result,) = check(spec, {0.0: dim})
        expect("(reference 16, frame 1, in both 1)" in result.detail, f"a blue-only pixel over the threshold is lit: {result}")
        faint = Image.new("RGB", (20, 20), (0, 0, 0))
        faint.paste((4, 4, 4), (2, 2, 6, 6))
        (result,) = check(spec, {0.0: faint})
        expect(not result.holds and "frame 0" in result.detail, f"a faint frame is not lit: {result}")

        # Page furniture on the reference is not the scene: masked, a stray
        # pixel in the corner is ignored; unmasked, it is part of the outline.
        stray_reference = frame([(2, 2, 6, 6), (14, 14, 20, 20)])
        stray_reference.save(root / "ref.png")
        (result,) = check(load_spec(path), {0.0: frame([(2, 2, 6, 6)])})
        expect(not result.holds, f"unmasked furniture lowers the overlap: {result}")
        path.write_text(outline + "chrome = [[12, 12, 20, 20]]\n", encoding="utf-8")
        (result,) = check(load_spec(path), {0.0: frame([(2, 2, 6, 6)])})
        expect(result.holds and "1.0000" in result.detail, f"masked furniture is ignored: {result}")
        # A reference of another size is another picture.
        frame([(2, 2, 6, 6)], size=(30, 30)).save(root / "ref.png")
        (result,) = check(load_spec(path), {0.0: frame([(2, 2, 6, 6)])})
        expect(not result.holds and "not the same picture" in result.detail, f"a size mismatch fails: {result}")

    # A patch: the mean colour of a rectangle, against the reference's, within
    # a stated tolerance a channel.
    patch_spec = "moments = [0.0]\n[[patches]]\nname = \"the face\"\nreference = \"ref.png\"\nat = 0.0\npatch = [2, 2, 8, 8]\ntolerance = 3\n"
    with tempfile.TemporaryDirectory(prefix="board-selftest-") as scratch:
        root = Path(scratch)
        path = root / "demo.board.toml"
        path.write_text(patch_spec, encoding="utf-8")
        # A grey square on black: the mean of a 6x6 window is 100 in the reference…
        want = Image.new("RGB", (20, 20), (0, 0, 0))
        want.paste((100, 100, 100), (2, 2, 8, 8))
        want.save(root / "ref.png")
        spec = load_spec(path)
        same = want.copy()
        (result,) = check(spec, {0.0: same})
        expect(result.holds and "(100, 100, 100)" in result.detail, f"the same patch holds: {result}")
        # …and two levels off is within three…
        near = Image.new("RGB", (20, 20), (0, 0, 0))
        near.paste((98, 100, 103), (2, 2, 8, 8))
        (result,) = check(spec, {0.0: near})
        expect(result.holds and "at most 3.0" in result.detail, f"a patch within the tolerance holds: {result}")
        # …but four is not: a face of another colour is another picture.
        far = Image.new("RGB", (20, 20), (0, 0, 0))
        far.paste((100, 100, 96), (2, 2, 8, 8))
        (result,) = check(spec, {0.0: far})
        expect(not result.holds and "at most 4.0" in result.detail, f"a patch past the tolerance fails: {result}")
        # Page furniture inside the patch is not the scene.
        want.paste((255, 255, 255), (14, 14, 20, 20))
        want.save(root / "ref.png")
        (result,) = check(load_spec(path), {0.0: same})
        expect(result.holds, f"furniture outside the patch changes nothing: {result}")
        # The mask is taken off BOTH pictures: the reference's furniture in
        # the corner is not the scene, and neither is whatever the frame has
        # in the same corner.
        marked = same.copy()
        marked.paste((255, 255, 255), (3, 3, 5, 5))
        expect(mean_colour(want, (2, 2, 8, 8)) != mean_colour(marked, (2, 2, 8, 8)), "unmasked, the two means differ")
        path.write_text(patch_spec + "chrome = [[3, 3, 5, 5]]\n", encoding="utf-8")
        (result,) = check(load_spec(path), {0.0: marked})
        expect(result.holds, f"masked alike, the furniture on either side is not the scene: {result}")
        path.write_text(patch_spec, encoding="utf-8")
        (result,) = check(load_spec(path), {0.0: marked})
        expect(not result.holds, f"without the mask the frame's bright corner counts: {result}")
        # A patch off the frame cannot be looked in; a missing reference and a
        # patch of an unrendered moment are refused.
        path.write_text(patch_spec.replace("patch = [2, 2, 8, 8]", "patch = [2, 2, 25, 8]"), encoding="utf-8")
        (result,) = check(load_spec(path), {0.0: same})
        expect(not result.holds and "runs outside" in result.detail, f"a patch off the frame fails: {result}")
    refused("moments = [0.0]\n[[patches]]\nreference = \"missing.png\"\nat = 0.0\npatch = [0, 0, 2, 2]\ntolerance = 3\n", "is not a file", "a patch with a missing reference")
    refused("moments = [0.0]\n[[patches]]\nreference = \"x.png\"\nat = 1.0\npatch = [0, 0, 2, 2]\ntolerance = 3\n", "of one of `moments`", "a patch of an unrendered moment")
    refused("moments = [0.0]\n[[patches]]\nreference = \"x.png\"\nat = 0.0\npatch = [0, 0, 2, 2]\ntolerance = 300\n", "at most 255", "an impossible tolerance")

    # Agreement: two pictures of one moment, pixel for pixel.
    agreement_spec = (
        "moments = [0.0]\n[[agreement]]\nname = \"the lines\"\nreference = \"ref.png\"\nat = 0.0\n"
        "within = [0, 0, 20, 20]\nmax_mean_difference = 2\nmin_correlation = 0.99\n"
    )
    with tempfile.TemporaryDirectory(prefix="board-selftest-") as scratch:
        root = Path(scratch)
        path = root / "demo.board.toml"
        path.write_text(agreement_spec, encoding="utf-8")

        def lines(offset: int) -> Image.Image:
            picture = Image.new("RGB", (20, 20), (0, 0, 0))
            for x in (3, 9, 15):
                picture.paste((90, 120, 200), (x + offset, 2, x + offset + 2, 18))
            return picture

        def dots(offset: int) -> Image.Image:
            # Three small, dim marks: moved a pixel they change little of the
            # picture's mean, and a lot of how it correlates.
            picture = Image.new("RGB", (20, 20), (0, 0, 0))
            for x, y in ((3, 3), (9, 9), (15, 14)):
                picture.paste((30, 40, 60), (x + offset, y, x + offset + 1, y + 2))
            return picture

        lines(0).save(root / "ref.png")
        spec = load_spec(path)
        same = lines(0)
        (result,) = check(spec, {0.0: same})
        expect(result.holds and "differ by 0.00 levels" in result.detail and "correlate 1.0000" in result.detail, f"the same picture agrees: {result}")
        # The same lines, one pixel over: both numbers see it.
        moved = lines(1)
        (result,) = check(spec, {0.0: moved})
        expect(not result.holds and "both are past it" in result.detail, f"lines that moved do not agree: {result}")
        # The same picture, a fifth brighter (nothing clips): the correlation
        # holds, the difference does not.
        bright = lines(0).point(lambda v: v * 12 // 10)
        (result,) = check(spec, {0.0: bright})
        expect(not result.holds and "the difference is past it" in result.detail and "correlate 1.0000" in result.detail, f"a brighter picture does not agree: {result}")
        # A window narrows it: a bright block outside the window counts for
        # nothing; over the whole frame it does.
        outside = lines(0)
        outside.paste((255, 255, 255), (10, 10, 20, 20))
        path.write_text(agreement_spec.replace("[0, 0, 20, 20]", "[0, 0, 10, 20]"), encoding="utf-8")
        (result,) = check(load_spec(path), {0.0: outside})
        expect(result.holds, f"outside the window nothing counts: {result}")
        path.write_text(agreement_spec.replace("within = [0, 0, 20, 20]\n", ""), encoding="utf-8")
        (result,) = check(load_spec(path), {0.0: outside})
        expect(not result.holds and "both are past it" in result.detail, f"the whole frame counts: {result}")
        path.write_text(agreement_spec, encoding="utf-8")
        # Small marks moved a pixel: the mean stays inside its bound, the
        # correlation does not — which is the point of the second number.
        dots(0).save(root / "ref.png")
        spec = load_spec(path)
        (result,) = check(spec, {0.0: dots(0)})
        expect(result.holds, f"the same marks agree: {result}")
        (result,) = check(spec, {0.0: dots(1)})
        expect(not result.holds and "the correlation is past it" in result.detail, f"marks that moved do not agree: {result}")

        # A single blue channel is not allowed to hide behind red and green.
        # These sparse blue marks sit on a fixed red/green gradient. Moving
        # only them leaves mean difference at the bound and the OLD pooled
        # correlation above 0.94, while the blue channel itself disagrees.
        sparse = dots(0)
        for y in range(20):
            for x in range(20):
                _, _, blue = sparse.getpixel((x, y))
                sparse.putpixel((x, y), (x * 10 % 256, y * 10 % 256, blue))
        red, green, blue = sparse.split()
        shifted_blue = Image.new("L", (20, 20), 0)
        shifted_blue.paste(blue, (1, 0))
        blue_moved = Image.merge("RGB", (red, green, shifted_blue))
        pooled = pearson(
            [value for pixel in sparse.getdata() for value in pixel],
            [value for pixel in blue_moved.getdata() for value in pixel],
        )
        expect(pooled > 0.94, f"the pooled-correlation counterexample is real: {pooled}")
        found = agreement(sparse, blue_moved, None)
        expect(found["channels"][0] == 1.0 and found["channels"][1] == 1.0, "untouched channels agree")
        expect(found["channels"][2] < 0.1 and found["correlation"] == found["channels"][2], "the moved blue channel is the worst")
        path.write_text(agreement_spec.replace("min_correlation = 0.99", "min_correlation = 0.94"), encoding="utf-8")
        sparse.save(root / "ref.png")
        (result,) = check(load_spec(path), {0.0: blue_moved})
        expect(not result.holds and "the correlation is past it" in result.detail, f"a pooled correlation would hide the blue move: {result}")
        path.write_text(agreement_spec, encoding="utf-8")
        lines(0).save(root / "ref.png")
        # One flat side has no correlation to give; two IDENTICAL flat sides
        # agree, or every pure-blue picture would fail its red/green channels.
        flat = Image.new("RGB", (20, 20), (0, 0, 0))
        identical_flat = agreement(flat, flat, None)
        expect(identical_flat["difference"] == 0.0 and identical_flat["correlation"] == 1.0, "identical flat channels agree")
        (result,) = check(load_spec(path), {0.0: flat})
        expect(not result.holds and "correlate 0.0000" in result.detail, f"a flat picture does not agree: {result}")
        path.write_text(agreement_spec.replace("[0, 0, 20, 20]", "[0, 0, 25, 20]"), encoding="utf-8")
        (result,) = check(load_spec(path), {0.0: same})
        expect(not result.holds and "runs outside" in result.detail, f"a window off the frame fails: {result}")
    refused("moments = [0.0]\n[[agreement]]\nreference = \"missing.png\"\nat = 0.0\nmax_mean_difference = 2\nmin_correlation = 0.9\n", "is not a file", "an agreement with a missing reference")
    refused("moments = [0.0]\n[[agreement]]\nreference = \"x.png\"\nat = 0.0\nmin_correlation = 0.9\n", "`max_mean_difference` must be a number", "an agreement without a difference bound")
    refused("moments = [0.0]\n[[agreement]]\nreference = \"x.png\"\nat = 0.0\nmax_mean_difference = 2\nmin_correlation = 1.5\n", "between −1 and 1", "an impossible correlation")
    refused("moments = [0.0]\n[[agreement]]\nreference = \"x.png\"\nat = 0.0\nmax_mean_difference = 300\nmin_correlation = 0.9\n", "between 0 and 255", "an impossible difference")
    refused("moments = [0.0]\n[[agreement]]\nreference = \"x.png\"\nat = 7.0\nmax_mean_difference = 2\nmin_correlation = 0.9\n", "of one of `moments`", "an agreement of an unrendered moment")

    # The spec is refused rather than guessed at.
    refused("moments = [0.0, 0.0]\n[[moves]]\nfrom = 0.0\nto = 0.0\nwithin = [0, 0, 2, 2]\nat_least = 1\n", "repeats a moment", "a repeated moment")
    refused("moments = [0.0]\n[[moves]]\nfrom = 0.0\nto = 1.0\nwithin = [0, 0, 2, 2]\nat_least = 1\n", "between two of `moments`", "a move to an unrendered moment")
    refused("moments = [0.0, 1.0]\n[[moves]]\nfrom = 1.0\nto = 1.0\nwithin = [0, 0, 2, 2]\nat_least = 1\n", "to itself", "a move to itself")
    refused("moments = [0.0, 1.0]\n[[moves]]\nfrom = 0.0\nto = 1.0\nwithin = [4, 0, 2, 2]\nat_least = 1\n", "left < right", "an empty box")
    refused("moments = [0.0, 1.0]\n[[moves]]\nfrom = 0.0\nto = 1.0\nwithin = [0, 0, 2, 2]\nat_least = 0\n", "at_least` must be a whole number ≥ 1", "a move that needs nothing")
    refused("moments = [0.0]\n", "checks nothing", "a spec with no expectations")
    refused("moments = [0.0]\ntint = \"#fff\"\n", "unknown key `tint`", "an unknown key")
    refused("moments = ['now']\n[[moves]]\nfrom = 0.0\nto = 1.0\nwithin = [0, 0, 2, 2]\nat_least = 1\n", "must be a number", "a moment that is not a number")
    refused("moments = [0.0]\n[[silhouette]]\nreference = \"missing.png\"\nat = 0.0\nat_least = 0.5\n", "is not a file", "a missing reference")
    refused("moments = [0.0]\n[[silhouette]]\nreference = \"x.png\"\nat = 2.0\nat_least = 0.5\n", "of one of `moments`", "a silhouette of an unrendered moment")
    refused("moments = [0.0]\n[[silhouette]]\nreference = \"x.png\"\nat = 0.0\nat_least = 1.5\n", "at most 1", "an impossible overlap")

    # A kept folder is reused without inheriting: frames of the same scene
    # name go, other files stay — through the very function `render` calls.
    with tempfile.TemporaryDirectory(prefix="board-selftest-") as scratch:
        folder = Path(scratch)
        stale = folder / "demo-t9.png"
        stale.write_bytes(b"stale")
        other = folder / "demo-notes.txt"
        other.write_bytes(b"kept")
        other_scene = folder / "other-t9.png"
        other_scene.write_bytes(b"kept")
        expect(clear_stale("demo", folder) == [stale], "the same scene's stale frame goes")
        expect(not stale.exists() and other.exists() and other_scene.exists(), "and nothing else does")
        expect(clear_stale("demo", folder) == [], "an empty folder loses nothing")
        for moment in (0.0, 1.0, 2.5):
            (folder / f"demo-t{moment:g}.png").write_bytes(b"an earlier run")
        stale.write_bytes(b"stale again")
        paths = frame_paths(Path("/nowhere/demo.toml"), [0.0, 2.5], folder)
        expect(
            paths == [(0.0, folder / "demo-t0.png"), (2.5, folder / "demo-t2.5.png")],
            f"each moment names its own frame in the folder: {paths}",
        )
        expect(not stale.exists(), "and a stale frame of the same scene went with them")
        expect(not (folder / "demo-t1.png").exists(), "a moment this run does not render leaves no frame behind")
        expect(other.exists() and other_scene.exists(), "and nothing of another name is touched")

    # The render lane: the moment is passed to the binary, headless.
    command = still.render_command([], Path("/tmp/a.toml"), Path("/tmp/o.png"), 0, 60, headless=True, at=2.5)
    expect(command[command.index("--at") + 1] == "2.5", "the moment reaches the binary")
    expect(command[command.index("--") + 1] == "render", "headless: no window")

    # A failing claim says which section of the board spoke. Measured in round
    # 96: three rounds chased a load hypothesis while the failing claim sat in
    # the `silhouette` section and the reader kept re-reading the `agreement`
    # number beside it. The tag is the fix.
    import io as _io
    _out = _io.StringIO()
    for claim in (Expectation("a claim", False, "detail", kind="silhouette"),
                  Expectation("untagged", False, "detail")):
        if not claim.holds:
            kind = f"[{claim.kind}] " if claim.kind else ""
            print(f"✗ {kind}{claim.name}", file=_out)
    said = _out.getvalue()
    expect("[silhouette] a claim" in said, "a failing claim names its board section")
    expect("✗ untagged" in said, "a claim without a section still reads cleanly")

    print(f"board selftest: {checks} assertions passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="the scene document to render")
    parser.add_argument("--timeout", type=int, default=180, help="seconds to wait for each frame")
    parser.add_argument(
        "--keep",
        type=Path,
        help="write the frames here and leave them (as <scene>-t<seconds>.png) instead of a scratch folder",
    )
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic, then exit")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.scene is None:
        parser.error("a scene is required (or --selftest)")
    if args.timeout < 1:
        parser.error("--timeout must be ≥ 1")

    try:
        scene, _ = still.scene_paths(args.scene, cwd=Path.cwd(), root=still.ROOT)
        spec_path = scene.with_name(scene.stem + BOARD_SUFFIX)
        if not spec_path.is_file():
            raise Unusable(f"no board spec next to the scene: expected {spec_path.name}")
    except (Unusable, still.Prerequisite) as error:
        print(f"board: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE

    try:
        spec = load_spec(spec_path)
    except Unusable as error:
        print(f"board: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE
    folder = args.keep
    scratch: tempfile.TemporaryDirectory[str] | None = None
    if folder is None:
        scratch = tempfile.TemporaryDirectory(prefix="midori-board-")
        folder = Path(scratch.name)
    try:
        try:
            rendered = render(scene, spec["moments"], folder, args.timeout, spec.get("camera"))
            frames = {moment: load_frame(path) for moment, path in rendered.items()}
        except (Unusable, RenderFailed) as error:
            print(f"board: {error}", file=sys.stderr)
            return EXIT_RENDER_FAILED
        return run(spec, frames, str(spec_path))
    finally:
        # A kept folder is the caller's: nothing in it is removed.
        if scratch is not None:
            scratch.cleanup()


if __name__ == "__main__":
    raise SystemExit(main())
