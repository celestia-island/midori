#!/usr/bin/env python3
"""Load the packaged midori component in a real browser and read what it drew.

This is the pixel half of W3a: a unit test cannot see a pixel, and the whole
claim of `midori-web` is that a scene document reaches a WebGL 2 context
through the component model. The probe navigates shirabe to the dist, waits
for the boot to settle, and reads two things the component publishes on its
canvas from inside its own draw: the centre pixel it just read back, and a
frame counter. A page-side readPixels cannot do it: the drawing buffer is not
preserved, and every read from another task came back [0, 0, 0, 0] (measured).
Background #0b1020 is about (1, 1, 4) on the canvas; a lit cube is well above
that, and a loop that runs puts the counter up while the probe watches.

The page always fetches its scene under the fixed name `cube.toml`
(`asset::SCENE_URL`): the packager copies the whole `scenes/` directory flat
into the dist, so `--scene` names the file the probe serves under that name —
one bundle, every scene, without a page-side URL parameter that tairitsu does
not expose yet. The expectations are the facts the glb behind each scene
carries: `--expect-texture` (the base-colour texture it uploaded, or the
`none` fallback), `--expect-joints` (the skin's joint count), `--expect-clip`
(the clip the document asked the file to play), `--expect-pose` (whether the
clip's translation channel moved between the two samples) and `--expect-centre`
(the RGB triple the published centre pixel must read: the light threshold
alone cannot tell a purple textured cube from the white fallback, since both
clear it).

Browser instance discipline (workspace rule 10.6). The rule says a browser
lane probes an already-running CDP endpoint (`/json/version`) and reuses it
before starting an instance, and that an instance it must start gets a fixed
persistent profile and a fixed port. What the installed shirabe supports:

- **Persistent profile: used when the binary supports it.** 0.3.0 reads
  `SHIRABE_PROFILE_DIR` and passes `--user-data-dir`, so the probe exports it
  (`--profile-dir`, default `<cache>/midori/web-probe-profile-<dist name>`).
  Older releases ignore the variable rather than refusing it, so the lane runs
  the same either way; the profile is simply not kept. A malformed value on a
  0.3.0 binary does not fail the health check: `/health` answers, the refusal
  shows up on `/navigate` as 503, and this probe surfaces it after retrying.
- **No CDP reuse yet.** `shirabe debug --help` in 0.3.0 still offers only
  `--port`, `--url` and `--proxy`; `/json/version` is used only to send
  `Browser.close`, and the debug HTTP API is shirabe's own surface, not CDP.
  Reusing an already-running endpoint remains an upstream gap.
- The debug API port stays a free port unless `--port` pins it. Several
  probes share a host and shirabe keeps a machine-wide tab lease for the same
  reason: two probes on one fixed port would collide and turn a shared host
  into a flaky red lane.

The probe still runs the rule's first step:  before it
starts a browser it asks the existing CDP endpoint (`--cdp-port`, default
9222, `0` disables) and prints what it found — a live endpoint is named and
the line says why it cannot be attached to. The browser it then starts is one
dedicated `shirabe debug`, reaped with its process group when the probe ends.

Usage: python3 tools/web_probe.py --dist <dist dir> [--port 0] [--scene NAME]
       python3 tools/web_probe.py --dist <dist dir> --expect-texture 8x8
       python3 tools/web_probe.py --dist <dist dir> --expect-centre 128,32,127
       python3 tools/web_probe.py --selftest
Exit codes: 0 the cube is on the canvas and the loop runs, 1 not, 2 could not run.
"""
from __future__ import annotations

import argparse
from pathlib import Path
import functools
import http.server
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

EXIT_OK, EXIT_FAILED, EXIT_ENV = 0, 1, 2

# The light level a lit cube reaches. Background #0b1020 is about (1, 1, 4) on
# the canvas, so the sum is 6; a cube centre is far above it either way.
LIT_SUM = 60


def verdict_probe(last):
    """The page answer as (exit code, one line for stderr).

    Split from the browser run so the decision itself can be tested without a
    browser: a probe whose verdict cannot fail guards nothing, and its own
    negative controls have to be checkable.
    """
    if not last or not last.get("canvas") or not last.get("gl"):
        return EXIT_FAILED, "no webgl2 canvas on the page"
    lines = []
    if last.get("error"):
        lines.append("the component reported: " + str(last["error"]))
    published = last.get("published") or []
    if len(published) != 3:
        # Keep whatever the error line said: a scene that failed to load is the
        # usual reason a pixel went missing, and the message is the diagnosis.
        lines.append("the component published no centre pixel")
        return EXIT_FAILED, chr(10).join(lines)
    lit = sum(published) > LIT_SUM
    verdict = "LIT" if lit else "dark"
    lines.append(f"published centre {published}: {verdict}")
    return (EXIT_OK if lit else EXIT_FAILED), chr(10).join(lines)


def verdict_loop(before, after):
    """The frame counter has to advance while the probe watches."""
    return (EXIT_OK if after > before else EXIT_FAILED), f"frames: {before} -> {after}"


def verdict_track(count, before, after):
    """The track has to reach a curve, not just run a clock.

    `verdict_clock` proves the clock advances; routing `position_at` back to
    `None` — the bug this slice replaced — leaves the clock advancing and the
    frames counting. This compares what a track actually read at two samples.

    `count` is how many tracks the document carries. Without it an empty
    reading is ambiguous: it is the right answer for a still scene and the
    wrong one for a scene whose tracks answered nothing (the adversarial seat
    measured that the first cut called the broken case green).
    """
    if count == 0:
        return EXIT_OK, "track: none (the scene carries no anim.track)"
    if not before or not after:
        return EXIT_FAILED, f"track: {count} in the document but none read ({before} -> {after})"
    if before != after:
        return EXIT_OK, f"track: {before} -> {after}"
    return EXIT_FAILED, f"track did not move: {before} -> {after}"

def verdict_clock(before, after):
    """The scene clock has to be a clock.

    A number that never moves is a track read at 0 forever — the bug W3b
    replaced. The frame counter advances either way, so it cannot stand in for
    this. Split out like the other verdicts so it can be checked without a
    browser.
    """
    if after > before:
        return EXIT_OK, f"clock: {before:.3f} -> {after:.3f}"
    return EXIT_FAILED, f"clock did not advance: {before} -> {after}"


# A texture size as the component publishes it: `WxH`, both positive, no spaces.
TEXTURE_SIZE = re.compile(r"[1-9][0-9]*x[1-9][0-9]*")


def parse_texture_want(value: str) -> str:
    """Validate an `--expect-texture` argument: none, any or WxH."""
    if value in ("none", "any") or TEXTURE_SIZE.fullmatch(value) is not None:
        return value
    raise argparse.ArgumentTypeError("expected none, any or WxH (e.g. 8x8)")


def verdict_texture(got, want):
    """`data-texture` against what the glb's base-colour slot must answer.

    The component publishes `none` for the 1x1 white fallback a textureless glb
    binds and `WxH` for the image it uploaded and sampled. `want` is `none`,
    `any` (a texture arrived, at whatever size) or the exact size the fixture
    carries. All three shapes have a red case below: a probe whose expectation
    cannot contradict the attribute guards nothing.
    """
    got = (got or "").strip()
    has_size = TEXTURE_SIZE.fullmatch(got) is not None
    if want == "none":
        if got == "none":
            return EXIT_OK, "texture: none (the fallback a textureless glb binds)"
        return EXIT_FAILED, f"texture: wanted none, the canvas reads {got!r}"
    if want == "any":
        if has_size:
            return EXIT_OK, f"texture: {got} arrived"
        return EXIT_FAILED, f"texture: wanted a texture, the canvas reads {got!r}"
    if TEXTURE_SIZE.fullmatch(want) is None:
        return EXIT_FAILED, f"texture: invalid expectation {want!r}"
    if got == want:
        return EXIT_OK, f"texture: {got}"
    return EXIT_FAILED, f"texture: wanted {want}, the canvas reads {got!r}"


def verdict_joints(got, want):
    """`data-joints` against the number of joints the glb's skin has.

    Zero for a file with no skin, the count for a skinned one. Reading the
    attribute is how the lane tells "the skinned file arrived" from "the cube
    drew" — the palette itself is what the picture proves.
    """
    if isinstance(want, bool) or not isinstance(want, int) or want < 0:
        return EXIT_FAILED, f"joints: invalid expectation {want!r}"
    try:
        count = int(got)
    except (TypeError, ValueError):
        return EXIT_FAILED, f"joints: the canvas reads {got!r}, not a count"
    if count == want:
        return EXIT_OK, f"joints: {count}"
    return EXIT_FAILED, f"joints: wanted {want}, the canvas reads {count}"


def verdict_clip(got, want):
    """`data-clip` against the clip the document asked the file to play.

    `want` is `any` (some clip is playing), the exact clip name, or `-` for
    no clip at all. An empty attribute is what all three "nothing plays" cases
    publish: the file carries no animation, the document names none, or the
    name it asks for is not in the file (native and the component both draw
    the bind pose then).
    """
    got = (got or "").strip()
    if want == "-":
        if got == "":
            return EXIT_OK, "clip: none"
        return EXIT_FAILED, f"clip: wanted none, the canvas reads {got!r}"
    if want == "any":
        if got:
            return EXIT_OK, f"clip: {got}"
        return EXIT_FAILED, "clip: wanted a clip, the canvas reads nothing"
    if not want:
        return EXIT_FAILED, "clip: invalid expectation ''"
    if got == want:
        return EXIT_OK, f"clip: {got}"
    return EXIT_FAILED, f"clip: wanted {want}, the canvas reads {got!r}"


def verdict_pose(before, after, want="moves"):
    """The clip's translation channel across two samples: moves / still / empty.

    `data-pose` is the position the played clip's translation channel speaks
    for at this instant, empty when no channel covers a translation. The call
    the lanes make asks for movement — `verdict_pose(before, after)` — and a
    run that must hold its last key passes `want="still"`. An empty reading is
    never an answer to an expectation: no translation channel at all is a
    different thing from one that held still.
    """
    if want not in ("moves", "still"):
        return EXIT_FAILED, f"pose: invalid expectation {want!r}"
    before = list(before or [])
    after = list(after or [])
    if not before or not after:
        return EXIT_FAILED, f"pose: empty (before {before}, after {after})"
    outcome = "moves" if before != after else "still"
    if outcome == want:
        return EXIT_OK, f"pose: {outcome} {before} -> {after}"
    return EXIT_FAILED, f"pose: wanted {want}, the clip answered {outcome} ({before} -> {after})"


# An expected centre pixel: three 8-bit channels written `R,G,B`.
CENTRE_CHANNEL = r"(?:0|[1-9][0-9]{0,2})"
CENTRE_WANT = re.compile(rf"{CENTRE_CHANNEL},{CENTRE_CHANNEL},{CENTRE_CHANNEL}")


def parse_centre_want(value: str) -> tuple[int, int, int]:
    """Validate an `--expect-centre` argument: three 0..255 channels, `R,G,B`."""
    message = "expected R,G,B as three 0..255 integers (e.g. 128,32,127)"
    if CENTRE_WANT.fullmatch(value) is None:
        raise argparse.ArgumentTypeError(message)
    channels = tuple(int(part) for part in value.split(","))
    if any(channel > 255 for channel in channels):
        raise argparse.ArgumentTypeError(message)
    return channels


def verdict_centre(published, want, tolerance=0):
    """The centre pixel the component read back against an expected RGB triple.

    `published` is the `data-center` triple the component publishes from inside
    its own draw. The light threshold in `verdict_probe` only says something
    bright sits at the centre: the 1x1 white fallback a textureless glb binds
    and the purple textured cube both clear it, so a draw that fell back to
    white stayed green until this expectation existed. Each channel is compared
    separately, within `tolerance` (0: exactly the bytes the reference run
    read). A missing or short triple is red, never a silent skip — an empty
    reading is the "no pixel" answer, not agreement with anything.
    """
    if (
        not isinstance(want, (tuple, list))
        or len(want) != 3
        or any(isinstance(c, bool) or not isinstance(c, int) for c in want)
        or any(not 0 <= c <= 255 for c in want)
    ):
        return EXIT_FAILED, f"centre: invalid expectation {want!r}"
    if isinstance(tolerance, bool) or not isinstance(tolerance, int) or not 0 <= tolerance <= 255:
        return EXIT_FAILED, f"centre: invalid tolerance {tolerance!r}"
    if (
        not isinstance(published, (tuple, list))
        or len(published) != 3
        or any(isinstance(c, bool) or not isinstance(c, (int, float)) for c in published)
    ):
        return EXIT_FAILED, f"centre: the canvas published no centre pixel ({published!r})"
    got = tuple(published)
    wanted = ",".join(str(channel) for channel in want)
    shown = ",".join(str(channel) for channel in got)
    if all(abs(channel - expectation) <= tolerance for channel, expectation in zip(got, want)):
        if tolerance == 0:
            return EXIT_OK, f"centre: {shown} (exact)"
        return EXIT_OK, f"centre: {shown} within ±{tolerance} of {wanted}"
    return EXIT_FAILED, f"centre: wanted {wanted} ±{tolerance}, the canvas reads {shown}"


def selftest() -> int:
    """The verdict negative controls, without a browser."""
    green = {"canvas": True, "gl": True, "published": [148, 148, 148], "frames": 6}
    cases = [
        ("a lit cube on a canvas", green, EXIT_OK),
        # These two carry a valid three-value `published` on purpose: without it
        # the `len(published) != 3` branch below fails the case too, and deleting
        # the canvas/gl guard would stay green (the adversarial seat measured
        # exactly that). With it, only the guard can make them fail.
        # A three-value `published` on purpose: without it the `len(published)
        # != 3` branch fails the case too, and deleting the canvas/gl guard
        # would stay green (the adversarial seat measured that). The two
        # clauses stay redundant for a `canvas: False` answer — a page with no
        # canvas has no `gl` either — which the real probe cannot tell apart
        # and does not need to.
        ("no canvas", {"canvas": False, "published": [148, 148, 148]}, EXIT_FAILED),
        ("a canvas without webgl2", {"canvas": True, "gl": False, "published": [148, 148, 148]}, EXIT_FAILED),
        ("a dark centre", dict(green, published=[1, 1, 4]), EXIT_FAILED),
        ("a centre just above the background", dict(green, published=[20, 20, 20]), EXIT_FAILED),
        ("no published pixel", dict(green, published=[]), EXIT_FAILED),
        ("a short pixel", dict(green, published=[148, 148]), EXIT_FAILED),
        ("an error is reported but the cube is lit", dict(green, error="stale"), EXIT_OK),
        # A missing pixel with an error attached: the reason has to survive
        # the branch, pinned so a rewrite cannot drop it.
        ("no pixel but an error to explain it", dict(green, published=[], error="fetch failed"), EXIT_FAILED),
    ]
    for name, last, want in cases:
        got, line = verdict_probe(last)
        if got != want:
            print(f"selftest: {name}: wanted {want}, got {got} ({line})", file=sys.stderr)
            return EXIT_ENV
        # The guard says which guard: a rewritten message that stops saying
        # "webgl2 canvas" would pass a test that only looks at the exit code.
        if name.startswith(("no canvas", "a canvas without webgl2")):
            if "webgl2 canvas" not in line:
                print(f"selftest: {name}: the guard stopped naming itself ({line})", file=sys.stderr)
                return EXIT_ENV
        if want == EXIT_FAILED and not line.strip():
            print(f"selftest: {name}: failed without a reason", file=sys.stderr)
            return EXIT_ENV
        # A failure that carries a built error line must keep it. The branch
        # already did; the case below makes that a contract instead of a habit,
        # so a rewrite of the message cannot quietly lose the reason.
        if want == EXIT_FAILED and last.get("error") and last["error"] not in line:
            print(f"selftest: {name}: dropped the error line", file=sys.stderr)
            return EXIT_ENV
    loops = [(6, 21, EXIT_OK), (6, 6, EXIT_FAILED), (9, 8, EXIT_FAILED)]
    for before, after, want in loops:
        got, line = verdict_loop(before, after)
        if got != want:
            print(f"selftest: loop {before}->{after}: wanted {want}, got {got} ({line})", file=sys.stderr)
            return EXIT_ENV
    clocks = [(0.4, 1.4, EXIT_OK), (0.4, 0.4, EXIT_FAILED), (1.4, 0.4, EXIT_FAILED)]
    for before, after, want in clocks:
        got, line = verdict_clock(before, after)
        if got != want:
            print(f"selftest: clock {before}->{after}: wanted {want}, got {got} ({line})", file=sys.stderr)
            return EXIT_ENV
    # Counted from the lists, not spelled out: emptying a case list while the
    # number stayed put would report a check it did not make (the seam seat
    # measured `+ 6` still printing 15 with the clock cases gone).
    tracks = [
        (0, [], [], EXIT_OK),  # a still scene: no track, nothing to read
        (1, [0.0, 1.0, 0.0], [0.5, 1.0, 0.0], EXIT_OK),
        (1, [0.0, 1.0, 0.0], [0.0, 1.0, 0.0], EXIT_FAILED),
        # One track in the document and nothing read: the bug this replaces.
        (1, [], [], EXIT_FAILED),
        (1, [], [0.5, 1.0, 0.0], EXIT_FAILED),
        (2, [], [], EXIT_FAILED),
    ]
    for count, before, after, want in tracks:
        got, line = verdict_track(count, before, after)
        if got != want:
            print(f"selftest: track count={count} {before}->{after}: wanted {want}, got {got} ({line})", file=sys.stderr)
            return EXIT_ENV
    # The published attribute verdicts: each expectation shape has a pass and
    # at least one contradiction that has to come back EXIT_FAILED.
    textures = [
        ("none", "none", EXIT_OK),
        ("4x4", "any", EXIT_OK),
        ("8x8", "8x8", EXIT_OK),
        # The fallback where a texture was asked for, a texture where the
        # fallback was expected, the wrong size, an attribute that is neither,
        # and an expectation that is not one of the three shapes.
        ("none", "8x8", EXIT_FAILED),
        ("8x8", "none", EXIT_FAILED),
        ("8x8", "16x16", EXIT_FAILED),
        ("none", "any", EXIT_FAILED),
        ("", "any", EXIT_FAILED),
        (None, "none", EXIT_FAILED),
        ("8x8", "8X8", EXIT_FAILED),
    ]
    for got, want, expected in textures:
        code, line = verdict_texture(got, want)
        if code != expected:
            print(f"selftest: texture {got!r} vs {want!r}: wanted {expected}, got {code} ({line})", file=sys.stderr)
            return EXIT_ENV
        if code == EXIT_FAILED and not line.strip():
            print(f"selftest: texture {got!r} vs {want!r}: failed without a reason", file=sys.stderr)
            return EXIT_ENV
    joints = [
        ("2", 2, EXIT_OK),
        (0, 0, EXIT_OK),
        # The count missing, zero where the skin should be, a count where the
        # file has no skin, a non-count, and a negative expectation.
        ("0", 2, EXIT_FAILED),
        (2, 0, EXIT_FAILED),
        ("two", 2, EXIT_FAILED),
        (None, 0, EXIT_FAILED),
        (2, -1, EXIT_FAILED),
    ]
    for got, want, expected in joints:
        code, line = verdict_joints(got, want)
        if code != expected:
            print(f"selftest: joints {got!r} vs {want!r}: wanted {expected}, got {code} ({line})", file=sys.stderr)
            return EXIT_ENV
        if code == EXIT_FAILED and not line.strip():
            print(f"selftest: joints {got!r} vs {want!r}: failed without a reason", file=sys.stderr)
            return EXIT_ENV
    clips = [
        ("slide", "slide", EXIT_OK),
        ("slide", "any", EXIT_OK),
        ("", "-", EXIT_OK),
        # No clip where a name was asked for, a clip where none was expected,
        # nothing where "any" was asked for, another name, and an empty
        # expectation that is not a name.
        ("", "slide", EXIT_FAILED),
        ("slide", "-", EXIT_FAILED),
        ("", "any", EXIT_FAILED),
        ("grow", "slide", EXIT_FAILED),
        ("slide", "", EXIT_FAILED),
    ]
    for got, want, expected in clips:
        code, line = verdict_clip(got, want)
        if code != expected:
            print(f"selftest: clip {got!r} vs {want!r}: wanted {expected}, got {code} ({line})", file=sys.stderr)
            return EXIT_ENV
        if code == EXIT_FAILED and not line.strip():
            print(f"selftest: clip {got!r} vs {want!r}: failed without a reason", file=sys.stderr)
            return EXIT_ENV
    poses = [
        # The two-argument call the lane makes asks for movement.
        ([1.0, 0.0, 0.0], [2.0, 0.0, 0.0], None, EXIT_OK),
        ([1.0, 0.0, 0.0], [2.0, 0.0, 0.0], "moves", EXIT_OK),
        # Sitting still where the clip should move, nothing read on either or
        # one side, and movement where a hold was expected: every one is red.
        ([1.0, 0.0, 0.0], [1.0, 0.0, 0.0], "moves", EXIT_FAILED),
        ([], [], "moves", EXIT_FAILED),
        ([1.0, 0.0, 0.0], [], "moves", EXIT_FAILED),
        ([], [2.0, 0.0, 0.0], "moves", EXIT_FAILED),
        ([1.0, 0.0, 0.0], [1.0, 0.0, 0.0], "still", EXIT_OK),
        ([1.0, 0.0, 0.0], [2.0, 0.0, 0.0], "still", EXIT_FAILED),
        ([], [], "still", EXIT_FAILED),
        ([1.0, 0.0, 0.0], [2.0, 0.0, 0.0], "bogus", EXIT_FAILED),
    ]
    for before, after, want, expected in poses:
        code, line = verdict_pose(before, after) if want is None else verdict_pose(before, after, want)
        if code != expected:
            print(f"selftest: pose {before}->{after} want={want}: wanted {expected}, got {code} ({line})", file=sys.stderr)
            return EXIT_ENV
        if code == EXIT_FAILED and not line.strip():
            print(f"selftest: pose {before}->{after} want={want}: failed without a reason", file=sys.stderr)
            return EXIT_ENV
    # The published centre pixel: a white fallback reads 148,148,148, which
    # clears LIT_SUM, so only an exact expectation separates it from the purple
    # the textured cube draws. Tolerance 0 means exact bytes; a given
    # tolerance is inclusive per channel, and anything malformed is red.
    #
    # MUT:web-centre-unchecked — answering EXIT_OK from verdict_centre reds the
    # 148,148,148 case; MUT:web-centre-tolerance-ignored — comparing with `==`
    # regardless of tolerance reds the [129,32,127] ±1 case;
    # MUT:web-centre-silent-empty — treating an empty reading as a pass reds
    # the [] / [128,32] / None cases.
    # MUT:web-centre-first-channel-only — comparing only the first channel reds
    # [128,99,127] ±0, where R sits inside the tolerance and G outside it, and
    # dropping any other channel reds [133,32,127] ±4 (R), [128,99,127] ±0 (G)
    # or [128,32,150] ±22 (B).
    # MUT:web-centre-abs-dropped — a one-sided `channel - expectation` reds
    # [126,32,127] ±1, the mirrored `expectation - channel` reds
    # [129,32,127] ±0, and a comparison that refuses a channel below the
    # expectation reds [127,32,127] ±1.
    # MUT:web-centre-aggregated — comparing the sum of absolute differences
    # reds [130,34,127] ±2 (two channels at the limit sum to four), and
    # comparing the signed sum reds [131,29,127] ±2 (+3 and -3 cancel).
    # MUT:web-centre-rounded — comparing rounded channels reds [128.4,32,127] ±0.
    # MUT:web-centre-bounds — accepting a fourth value, a negative channel, a
    # bool, or refusing the legal ±255 tolerance reds the four-value, negative,
    # bool and ±255 rows below. Accepting 256 is reds by the ±256 row instead.
    centres = [
        ([128, 32, 127], (128, 32, 127), 0, EXIT_OK),
        ([148, 148, 148], (128, 32, 127), 0, EXIT_FAILED),
        # The legal endpoints themselves: a guard narrowed to `0 < c <= 255`
        # or `0 <= c < 255` would refuse the CLI's own `--expect-centre 0,0,0`
        # / `255,255,255` while every table row above stayed green.
        ([0, 0, 0], (0, 0, 0), 0, EXIT_OK),
        ([255, 255, 255], (255, 255, 255), 0, EXIT_OK),
        ([129, 32, 127], (128, 32, 127), 0, EXIT_FAILED),
        ([129, 32, 127], (128, 32, 127), 1, EXIT_OK),
        # Below the expectation as well as above it: a comparison that forgot
        # `abs` still passes every row that only moves a channel upwards.
        ([127, 32, 127], (128, 32, 127), 1, EXIT_OK),
        ([126, 32, 127], (128, 32, 127), 1, EXIT_FAILED),
        # The canvas publishes Numbers, so a fractional reading is compared as
        # it stands: exact is exact, and a rounding comparison would pass the
        # first of these two.
        ([128.4, 32, 127], (128, 32, 127), 0, EXIT_FAILED),
        ([128.4, 32, 127], (128, 32, 127), 1, EXIT_OK),
        ([132, 32, 127], (128, 32, 127), 4, EXIT_OK),
        ([133, 32, 127], (128, 32, 127), 4, EXIT_FAILED),
        # Two channels move together: inside the limit each, out of it summed,
        # and one of them already out where a signed sum cancels to zero.
        ([130, 34, 127], (128, 32, 127), 2, EXIT_OK),
        ([131, 29, 127], (128, 32, 127), 2, EXIT_FAILED),
        ([128, 32, 150], (128, 32, 127), 23, EXIT_OK),
        ([128, 99, 127], (128, 32, 127), 0, EXIT_FAILED),
        ([128, 60, 127], (128, 32, 127), 0, EXIT_FAILED),
        ([128, 32, 150], (128, 32, 127), 22, EXIT_FAILED),
        # The tolerance ceiling the CLI accepts is part of the contract.
        ([128, 32, 127], (128, 32, 127), 255, EXIT_OK),
        ([], (128, 32, 127), 0, EXIT_FAILED),
        ([128, 32], (128, 32, 127), 0, EXIT_FAILED),
        ([128, 32, 127, 0], (128, 32, 127), 0, EXIT_FAILED),
        (None, (128, 32, 127), 0, EXIT_FAILED),
        ([128, 32, 127], (128, 32), 0, EXIT_FAILED),
        ([128, 32, 127], (128, 32, 127, 0), 0, EXIT_FAILED),
        ([128, 32, 127], (128, 32, 256), 0, EXIT_FAILED),
        # A negative channel, a bool standing in for 1 and a bool tolerance are
        # malformed even where both readings would compare equal.
        ([-1, 32, 127], (-1, 32, 127), 0, EXIT_FAILED),
        ([128, 32, 1], (128, 32, True), 0, EXIT_FAILED),
        ([128, 32, True], (128, 32, 1), 0, EXIT_FAILED),
        ([128, 32, 127], (128, 32, 127), True, EXIT_FAILED),
        ([128, 32, 127], "128,32,127", 0, EXIT_FAILED),
        ([128, 32, 127], (128, 32, 127), -1, EXIT_FAILED),
        ([128, 32, 127], (128, 32, 127), 256, EXIT_FAILED),
    ]
    for published, want, tolerance, expected in centres:
        code, line = verdict_centre(published, want, tolerance)
        if code != expected:
            print(
                f"selftest: centre {published!r} vs {want!r} ±{tolerance}: wanted {expected}, got {code} ({line})",
                file=sys.stderr,
            )
            return EXIT_ENV
        if code == EXIT_FAILED and not line.strip():
            print(
                f"selftest: centre {published!r} vs {want!r} ±{tolerance}: failed without a reason",
                file=sys.stderr,
            )
            return EXIT_ENV
    # The CLI's texture expectation parser has to refuse what it does not
    # understand: a typo in a lane's --expect-texture must not silently become
    # a comparison against a string no attribute ever takes.
    bad_textures = ["", "none!", "8X8", "0x0", "8x8x8"]
    for bad in bad_textures:
        try:
            parse_texture_want(bad)
            rejected = False
        except argparse.ArgumentTypeError:
            rejected = True
        if not rejected:
            print(f"selftest: parse_texture_want accepted {bad!r}", file=sys.stderr)
            return EXIT_ENV
    # The centre expectation parser: what the lane writes has to parse (a
    # parser that refused everything would pass a negative-only test) and
    # anything that is not three 8-bit channels has to be refused.
    #
    # MUT:web-centre-parser-accepts-anything — returning a default triple
    # instead of raising on a fullmatch miss reds the bad_centres loop on its
    # first input.
    good_centres = ["0,0,0", "128,32,127", "255,255,255"]
    for good in good_centres:
        try:
            parsed = parse_centre_want(good)
        except argparse.ArgumentTypeError as error:
            print(f"selftest: parse_centre_want refused {good!r}: {error}", file=sys.stderr)
            return EXIT_ENV
        if parsed != tuple(int(part) for part in good.split(",")):
            print(f"selftest: parse_centre_want read {good!r} as {parsed!r}", file=sys.stderr)
            return EXIT_ENV
    bad_centres = [
        "",
        "128,32",
        "128,32,127,9",
        "128,32,256",
        "256,0,0",
        "0,256,0",
        "-1,32,127",
        "128, 32,127",
        "128,32,127 ",
        "a,b,c",
        "128.0,32,127",
        "0128,32,127",
    ]
    for bad in bad_centres:
        try:
            parse_centre_want(bad)
            rejected = False
        except argparse.ArgumentTypeError:
            rejected = True
        if not rejected:
            print(f"selftest: parse_centre_want accepted {bad!r}", file=sys.stderr)
            return EXIT_ENV
    # The argument-to-verdict wiring in `apply_expectations` — the path a
    # lane actually takes. Calling `verdict_centre` directly cannot see a
    # deleted `--expect-centre` block in `main`: the adversarial seat measured
    # the whole block deleted with every verdict-table case still green.
    # MUT:web-centre-wiring-dropped — deleting the centre block in
    # `apply_expectations` reds both wiring cases.
    checks = 0
    wiring_args = argparse.Namespace(
        expect_texture="8x8",
        expect_joints=None,
        expect_clip=None,
        expect_pose=None,
        expect_centre=(128, 32, 127),
        centre_tolerance=0,
    )
    last = {"texture": "8x8", "published": [128, 32, 127]}
    checks += 1
    if apply_expectations(wiring_args, last, {}) != EXIT_OK:
        print("selftest: the centre wiring passes the right expectation", file=sys.stderr)
        return EXIT_ENV
    checks += 1
    if apply_expectations(wiring_args, {"texture": "8x8", "published": [148, 148, 148]}, {}) != EXIT_FAILED:
        print("selftest: the centre wiring fails the wrong expectation", file=sys.stderr)
        return EXIT_ENV
    checks += 1
    if apply_expectations(wiring_args, {"texture": "none", "published": [128, 32, 127]}, {}) != EXIT_FAILED:
        print("selftest: the wiring still judges the texture it was given", file=sys.stderr)
        return EXIT_ENV

    # The persistent-profile seam (rule 10.6): the child must carry the profile
    # directory in its environment, the default must stay out of the served dist
    # (and out of the cargo target tree), and the wiring in `main` must actually
    # pass it — a deleted `env=` argument is invisible to a table test, so the
    # source is pinned the way the centre block is pinned above.
    #
    # MUT:probe-profile-not-exported — dropping the env entry reds the first case;
    # MUT:probe-profile-default-lost — returning None for the default reds the
    # second; MUT:probe-profile-wiring-dropped — deleting the `env=` argument
    # reds the source pin; MUT:probe-profile-parent-env-lost — building the
    # child env from `base_env or {}` reds the PATH case.
    checks += 1
    env = probe_child_env('/tmp/probe-profile', base_env={})
    if env.get('SHIRABE_PROFILE_DIR') != '/tmp/probe-profile':
        print("selftest: the child environment carries the profile directory", file=sys.stderr)
        return EXIT_ENV
    # The parent environment survives: the child needs PATH to find shirabe.
    checks += 1
    kept = probe_child_env('/tmp/probe-profile', base_env={'PATH': '/bin'})
    if kept.get('PATH') != '/bin':
        print("selftest: the child environment keeps the parent environment", file=sys.stderr)
        return EXIT_ENV
    # A directory-shaped dist (the only shape `--dist` accepts) defaults to the
    # cache, never inside the dist it serves.
    checks += 1
    cached = probe_profile_dir(None, '/tmp/dist-web')
    if os.path.basename(cached) != 'web-probe-profile-dist-web' or '/tmp/dist-web' in cached:
        print(f'selftest: the default profile stays out of the dist: {cached}', file=sys.stderr)
        return EXIT_ENV
    checks += 1
    explicit = probe_profile_dir('/tmp/pinned', '/tmp/dist-web')
    if explicit != os.path.abspath('/tmp/pinned'):
        print(f'selftest: an explicit profile directory wins: {explicit}', file=sys.stderr)
        return EXIT_ENV
    # The wiring is source-pinned: a table test cannot see `main` dropping the
    # argument (the deleted-centre-block lesson, above).
    checks += 1
    own_source = Path(__file__).read_text(encoding="utf-8")
    # The pin's own text contains the call once, so the real wiring makes two:
    # a deleted `env=` line drops the count to one and this check fails.
    if own_source.count("env=probe_child_env(profile_dir)") != 2:
        print("selftest: main hands the child its profile environment", file=sys.stderr)
        return EXIT_ENV
    checks += 1
    if own_source.count("probe_profile_dir(args.profile_dir, dist)") != 2:
        print("selftest: main passes the resolved dist to the profile helper", file=sys.stderr)
        return EXIT_ENV
    checks += 1
    if own_source.count("return os.path.abspath(explicit)") != 2:
        print("selftest: an explicit profile directory is made absolute", file=sys.stderr)
        return EXIT_ENV

    # The dist server's scene replacement: a real throwaway directory and the
    # real handler over loopback, no browser. Two `/cube.toml` requests both
    # have to answer with the chosen scene.
    serve_checks = selftest_scene_replacement()
    if serve_checks < 0:
        return EXIT_ENV

    # The rule 10.6 preflight line: it must name a live endpoint, say it cannot
    # be attached to, and never claim a reuse shirabe cannot perform; with no
    # endpoint it says so and that a dedicated browser follows.
    cdp_lines = [
        (0, None, ("preflight disabled",)),
        (9222, None, ("no endpoint at 127.0.0.1:9222", "dedicated shirabe debug")),
        (
            9222,
            "Chrome/155.0.8059.39",
            ("Chrome/155.0.8059.39", "cannot attach", "upstream gap"),
        ),
    ]
    for port, browser, wants in cdp_lines:
        line = cdp_probe_line(port, browser)
        for want in wants:
            if want not in line:
                print(
                    f"selftest: cdp line port={port} browser={browser!r}: wanted {want!r} in {line!r}",
                    file=sys.stderr,
                )
                return EXIT_ENV
        if browser and "reusing" in line:
            print(f"selftest: cdp line claimed a reuse: {line!r}", file=sys.stderr)
            return EXIT_ENV

    # The endpoint probe itself, against loopback servers: a live
    # /json/version answers its Browser string, an answer without one is not a
    # CDP endpoint, a closed port answers nothing, and port 0 turns it off.
    # Without the live server an always-None probe would pass every line case.
    def serve_version(payload: dict) -> tuple[http.server.ThreadingHTTPServer, int]:
        class VersionHandler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802 - the stdlib method name
                body = json.dumps(payload).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_args) -> None:
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), VersionHandler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        return server, server.server_address[1]

    server, live_port = serve_version({"Browser": "Chrome/155.0.8059.39"})
    try:
        got = cdp_version(live_port)
    finally:
        server.shutdown()
        server.server_close()
    if got != "Chrome/155.0.8059.39":
        print(f"selftest: cdp probe on a live endpoint answered {got!r}", file=sys.stderr)
        return EXIT_ENV
    server, empty_port = serve_version({"Protocol-Version": "1.3"})
    try:
        got = cdp_version(empty_port)
    finally:
        server.shutdown()
        server.server_close()
    if got is not None:
        print(f"selftest: cdp probe accepted an answer without Browser: {got!r}", file=sys.stderr)
        return EXIT_ENV
    got = cdp_version(free_port(), timeout=0.2)
    if got is not None:
        print(f"selftest: cdp probe answered on a closed port: {got!r}", file=sys.stderr)
        return EXIT_ENV
    if cdp_version(0) is not None:
        print("selftest: cdp probe ran with port 0 (disabled)", file=sys.stderr)
        return EXIT_ENV

    verdicts = (
        len(cases) + len(loops) + len(clocks) + len(tracks) + len(textures)
        + len(joints) + len(clips) + len(poses) + len(centres)
        + len(bad_textures) + len(good_centres) + len(bad_centres)
        + checks
        + len(cdp_lines) + 4
    )
    print(
        f"web_probe selftest: {verdicts} verdicts checked, {serve_checks} serve checks passed"
    )
    return EXIT_OK


def probe_profile_dir(explicit, dist):
    """The persistent browser profile the child keeps across probe runs.

    `--profile-dir` wins. Otherwise the profile lives in the user's cache
    directory keyed by the dist's own name: inside the dist would hand the
    profile to the page the probe serves (same origin, cookies and storage
    readable), and beside it inside `target/` would let `cargo clean` delete
    the very thing a "persistent" profile is for.
    """
    if explicit:
        return os.path.abspath(explicit)
    dist = os.path.abspath(dist)
    cache = os.environ.get("XDG_CACHE_HOME") or os.path.join(
        os.path.expanduser("~"), ".cache"
    )
    return os.path.join(cache, "midori", "web-probe-profile-" + os.path.basename(dist))


def probe_child_env(profile_dir, base_env=None):
    """The environment the `shirabe debug` child runs with.

    Sets `SHIRABE_PROFILE_DIR` so shirabe >= 0.3.0 keeps the browser profile
    across runs (rule 10.6's persistent profile). Older shirabe ignores the
    variable instead of failing, which is what makes this safe to always set.
    """
    env = dict(os.environ if base_env is None else base_env)
    if profile_dir:
        env["SHIRABE_PROFILE_DIR"] = profile_dir
    return env


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def call(base: str, path: str, body=None):
    req = urllib.request.Request(
        base + path,
        method="POST" if body is not None else "GET",
        data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json"},
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(req, timeout=30) as resp:
        return json.loads(resp.read())


def wait_healthy(base: str, timeout: float) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            call(base, "/health")
            return
        except Exception:  # noqa: BLE001 - probe loop
            time.sleep(0.2)
    raise RuntimeError(f"shirabe at {base} never became healthy")


# The conventional Chrome DevTools port probed before a browser is started
# (workspace rule 10.6); `0` turns the probe off.
DEFAULT_CDP_PORT = 9222


def cdp_version(port: int, timeout: float = 1.0) -> str | None:
    """The browser string an existing CDP endpoint on `port` answers, or None.

    `GET /json/version` is the rule 10.6 probe. shirabe cannot attach to that
    endpoint (see the module doc), so the caller only reports the finding: the
    probe exists so the rule's first step runs and its outcome is visible
    instead of being skipped silently.
    """
    if port <= 0:
        return None
    url = f"http://127.0.0.1:{port}/json/version"
    try:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(url, timeout=timeout) as response:
            answer = json.loads(response.read())
    except (OSError, ValueError):
        return None
    browser = answer.get("Browser") if isinstance(answer, dict) else None
    return browser if isinstance(browser, str) and browser else None


def cdp_probe_line(port: int, browser: str | None) -> str:
    """One line saying what the rule 10.6 preflight found and what follows."""
    if port <= 0:
        return "cdp: preflight disabled (--cdp-port 0)"
    if browser:
        return (
            f"cdp: 127.0.0.1:{port} answers {browser!r}; shirabe cannot attach to "
            "an existing CDP endpoint (upstream gap) — starting a dedicated shirabe debug"
        )
    return f"cdp: no endpoint at 127.0.0.1:{port} — starting a dedicated shirabe debug"


# The fixed URL the component fetches its scene from (asset::SCENE_URL).
SCENE_URL = "cube.toml"


def scene_handler(directory: str, scene: bytes | None):
    """The request handler `serve` runs: replace every `/cube.toml` answer.

    Split out of `serve` so the selftest can construct and drive it without a
    browser. The mut seat's survivor E replaced only the FIRST `/cube.toml`
    answer and stayed green: a lane navigates once and the page fetches the
    scene once, so the end-to-end pin only covered "no replacement at all".
    `selftest_scene_replacement` fetches the URL twice through this handler.
    """

    class Handler(http.server.SimpleHTTPRequestHandler):
        def do_GET(self) -> None:  # noqa: N802 - the stdlib method name
            if scene is not None and self.path.split("?", 1)[0] == "/" + SCENE_URL:
                self.send_response(200)
                self.send_header("Content-Type", "application/toml")
                self.send_header("Content-Length", str(len(scene)))
                self.end_headers()
                self.wfile.write(scene)
                return
            super().do_GET()

    return functools.partial(Handler, directory=directory)


def serve(
    directory: str, port: int, scene: bytes | None = None
) -> http.server.ThreadingHTTPServer:
    """Serve the dist, answering every scene URL with `scene` when the probe chose one.

    The component always asks for `cube.toml`; answering that request with the
    chosen scene leaves the dist untouched and lets one bundle drive every
    scene document the packager copied into it.
    """
    handler = scene_handler(directory, scene)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def selftest_scene_replacement() -> int:
    """Serve a throwaway dist on loopback and fetch the scene URL twice.

    Returns how many checks passed, or -1 after printing what failed, so the
    selftest's count is the count of checks actually made: deleting a check
    while the number stayed put would report a check that never ran.

    MUT:web-serve-first-only — answering only the first `/cube.toml` request
    with the chosen scene and falling through afterwards reds the second
    fetch; MUT:web-serve-no-query-strip — comparing `self.path` without
    splitting at `?` reds the query fetch; MUT:web-serve-always-replaces —
    dropping the `scene is not None` guard reds the own-file fetch.
    """
    scratch = tempfile.mkdtemp(prefix="web-probe-serve-")
    try:
        own_scene = b"scene = 'the dist file'\n"
        page_bytes = b'<!doctype html><canvas id="midori"></canvas>'
        chosen = b"scene = 'the probe chose this one'\n"
        with open(os.path.join(scratch, "cube.toml"), "wb") as handle:
            handle.write(own_scene)
        with open(os.path.join(scratch, "index.html"), "wb") as handle:
            handle.write(page_bytes)

        def get(base: str, path: str) -> bytes:
            # Proxies off: the dist server is bound to loopback.
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            with opener.open(base + path, timeout=10) as resp:
                return resp.read()

        server = serve(scratch, 0, chosen)
        base = f"http://127.0.0.1:{server.server_address[1]}"
        try:
            first = get(base, "/cube.toml")
            second = get(base, "/cube.toml")
            with_query = get(base, "/cube.toml?cache=2")
            page = get(base, "/index.html")
        finally:
            server.shutdown()
            server.server_close()
        untouched = serve(scratch, 0)
        try:
            own = get(f"http://127.0.0.1:{untouched.server_address[1]}", "/cube.toml")
        finally:
            untouched.shutdown()
            untouched.server_close()
        checks = [
            (first == chosen, "the first /cube.toml answer is the chosen scene"),
            (second == chosen, "the second /cube.toml answer is the chosen scene too"),
            (with_query == chosen, "a query string does not defeat the replacement"),
            (page == page_bytes, "a path that is not the scene still comes from the directory"),
            (own == own_scene, "with no scene chosen the dist's own cube.toml is served"),
        ]
        for number, (holds, what) in enumerate(checks, start=1):
            if not holds:
                print(f"selftest: serve check {number}: {what} failed", file=sys.stderr)
                return -1
        return len(checks)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


# What the page answers. The canvas is the one the component made (`#midori`);
# the pixel and the frame count are what it published from inside its draw.
PROBE = r"""
(() => {
  const canvas = document.getElementById('midori');
  if (!canvas) return {canvas: false};
  const gl = canvas.getContext('webgl2');
  if (!gl) return {canvas: true, gl: false};
  const w = gl.drawingBufferWidth, h = gl.drawingBufferHeight;
  return {
    canvas: true, gl: true, w, h,
    ready: document.documentElement.getAttribute('data-tairitsu-ready') || null,
    frames: Number(canvas.getAttribute('data-frames') || 0),
    published: (canvas.getAttribute('data-center') || '').split(',').map(Number),
    // The clock the frame was built at. A scene with a track reads it into its
    // curves; a still scene carries it too, so a number that never moves is
    // either a still scene or a clock that is not wired.
    clock: Number(canvas.getAttribute('data-clock') || 0),
    // What the tracks read at that clock, if the scene has any.
    // An empty attribute means the scene has no track; `''.split(',')` is [''],
    // which `Number` turns into [0] — a track that never moves.
    track: (canvas.getAttribute('data-track') || '').split(',').filter((s) => s !== '').map(Number),
    // How many tracks the document carries: an empty `track` means 'no
    // track' only when this is 0.
    trackCount: Number(canvas.getAttribute('data-tracks') || 0),
    // The base-colour texture the glb carried: `WxH` or 'none' for the 1x1
    // white fallback a textureless glb binds.
    texture: canvas.getAttribute('data-texture'),
    // How many joints the loaded glb's skin has: 0 for a file with no skin.
    joints: Number(canvas.getAttribute('data-joints') || 0),
    // The clip the document asked the file to play: empty when nothing plays.
    clip: canvas.getAttribute('data-clip') || '',
    // The translation the clip speaks for at this instant, empty when no
    // channel covers a translation. An empty attribute is `[]` here, not
    // `[0]` — `''.split(',')` would turn "nothing" into a position.
    pose: (canvas.getAttribute('data-pose') || '').split(',').filter((s) => s !== '').map(Number),
    // The frame the tracks read, beside the clock: a `clock = "frame"` scene
    // answers this number, and the two tell which clock a scene is on.
    frame: Number(canvas.getAttribute('data-frame') || 0),
    // The state the anim machine is in: empty when the document has none.
    state: canvas.getAttribute('data-state') || '',
    error: canvas.getAttribute('data-error'),
  };
})()
"""


def apply_expectations(args, last, after_probe):
    """Run every `--expect-*` the lane asked for against the two samples.

    Returns EXIT_OK when all asked-for verdicts pass, EXIT_FAILED after
    printing the first that did not. A separate function so the selftest can
    exercise the argument-to-verdict wiring the lanes actually take — a
    deleted `--expect-centre` block used to stay invisible to a fast lane
    that only called `verdict_centre` directly (measured).

    MUT:web-centre-wiring-dropped — deleting the `--expect-centre` block here
    reds the selftest's wiring cases (the wrong centre fails the process, the
    right one passes).
    """
    if args.expect_texture is not None:
        code, line = verdict_texture(last.get("texture"), args.expect_texture)
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
    if args.expect_joints is not None:
        code, line = verdict_joints(last.get("joints"), args.expect_joints)
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
    if args.expect_clip is not None:
        code, line = verdict_clip(last.get("clip"), args.expect_clip)
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
    if args.expect_pose is not None:
        code, line = verdict_pose(
            last.get("pose"), after_probe.get("pose"), args.expect_pose
        )
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
    if args.expect_centre is not None:
        code, line = verdict_centre(
            last.get("published"), args.expect_centre, args.centre_tolerance
        )
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
    return EXIT_OK


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--selftest", action="store_true", help="check the verdict without a browser")
    parser.add_argument("--dist")
    parser.add_argument("--shirabe-bin", default="shirabe")
    parser.add_argument(
        "--profile-dir",
        help="SHIRABE_PROFILE_DIR for the child browser (shirabe >= 0.3.0); "
        "a persistent profile shared by consecutive runs, default: "
        "$XDG_CACHE_HOME/midori/web-probe-profile-<dist name> "
        "(or ~/.cache/...), never inside the dist it serves",
    )
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument(
        "--cdp-port",
        type=int,
        default=DEFAULT_CDP_PORT,
        metavar="PORT",
        help="probe an existing CDP endpoint's /json/version first (rule 10.6); 0 disables",
    )
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument(
        "--scene",
        metavar="NAME",
        help="scene TOML inside --dist to serve as cube.toml (default: the dist's own cube.toml)",
    )
    parser.add_argument(
        "--expect-texture",
        type=parse_texture_want,
        metavar="{none,any,WxH}",
        help="what data-texture must say: the fallback, any size, or exactly WxH",
    )
    parser.add_argument(
        "--expect-joints",
        type=int,
        metavar="N",
        help="what data-joints must say: the skin's joint count",
    )
    parser.add_argument(
        "--expect-clip",
        metavar="{any,NAME,-}",
        help="what data-clip must say; - means no clip plays",
    )
    parser.add_argument(
        "--expect-pose",
        choices=("moves", "still"),
        help="what the clip's translation channel must do between the two samples",
    )
    parser.add_argument(
        "--expect-centre",
        type=parse_centre_want,
        metavar="R,G,B",
        help="what the published centre pixel must read: three 0..255 channels",
    )
    parser.add_argument(
        "--centre-tolerance",
        type=int,
        default=0,
        metavar="N",
        help="how far each centre channel may sit from --expect-centre (default 0: exact)",
    )
    # A scene with an `anim.track` slides its model, so the centre of the frame
    # is background at some instants and not at others. The clock proof is what
    # matters there; requiring a lit centre would make a moving scene look
    # broken.
    parser.add_argument(
        "--allow-dark",
        action="store_true",
        help="a tracked scene may not have its model at the centre",
    )
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if not args.dist:
        parser.error("--dist is required unless --selftest")
    if not 0 <= args.centre_tolerance <= 255:
        parser.error("--centre-tolerance must be between 0 and 255")
    if args.centre_tolerance and args.expect_centre is None:
        parser.error("--centre-tolerance needs --expect-centre")
    if not shutil.which(args.shirabe_bin):
        print("could not run: no shirabe on PATH", file=sys.stderr)
        return EXIT_ENV
    dist = os.path.abspath(args.dist)
    if not os.path.isfile(os.path.join(dist, "index.html")):
        print(f"could not run: no index.html under {dist}", file=sys.stderr)
        return EXIT_ENV
    scene_bytes = None
    if args.scene is not None:
        scene_path = os.path.join(dist, args.scene)
        if not os.path.isfile(scene_path):
            print(f"could not run: no {args.scene} under {dist}", file=sys.stderr)
            return EXIT_ENV
        with open(scene_path, "rb") as handle:
            scene_bytes = handle.read()

    server = serve(dist, free_port(), scene_bytes)
    page_port = server.server_address[1]
    debug_port = args.port or free_port()
    base = f"http://127.0.0.1:{debug_port}"
    # Rule 10.6's first step, printed so the gap is visible in every run: a CDP
    # endpoint that is already up cannot be reused by shirabe 0.3.0 either, so
    # the probe records what it found and starts its own browser below.
    print(cdp_probe_line(args.cdp_port, cdp_version(args.cdp_port)), file=sys.stderr)
    profile_dir = probe_profile_dir(args.profile_dir, dist)
    browser = subprocess.Popen(
        [args.shirabe_bin, "debug", "--port", str(debug_port)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
        env=probe_child_env(profile_dir),
    )
    try:
        wait_healthy(base, 30.0)
        # `/health` is up before Chromium is; a navigate in that window answers
        # 503. Retry it for a few seconds rather than racing (measured: three
        # runs in a row died here with the server healthy).
        deadline = time.time() + 30.0
        while True:
            try:
                call(base, "/navigate", {"url": f"http://127.0.0.1:{page_port}/index.html"})
                break
            except urllib.error.HTTPError as error:
                if error.code != 503 or time.time() > deadline:
                    raise
                time.sleep(0.5)
        deadline = time.time() + args.timeout
        last = None
        while time.time() < deadline:
            last = call(base, "/evaluate", {"expression": PROBE}).get("data", {}).get("result")
            if last and last.get("canvas") and last.get("gl") and int(last.get("frames") or 0) > 5:
                break
            time.sleep(0.5)
        print(json.dumps(last))
        code, line = verdict_probe(last)
        print(line, file=sys.stderr)
        # A tracked scene may have moved its model off the centre: the clock
        # proof below is what such a run is for, and a dark centre is not a
        # failure there. Without `--allow-dark` a dark centre still fails.
        if code != EXIT_OK and not (
            args.allow_dark and last and len(last.get("published") or []) == 3
        ):
            # Spelled out: the gate audit reads for a failure return inside
            # a branch, not a variable that happens to hold one.
            return EXIT_FAILED
        # The loop proof: the counter advances while we watch.
        before = int(last.get("frames") or 0)
        time.sleep(1.0)
        after_probe = call(base, "/evaluate", {"expression": PROBE}).get("data", {}).get("result") or {}
        after = int(after_probe.get("frames") or 0)
        code, line = verdict_loop(before, after)
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
        # And the scene clock has to be a clock: a number that never moves is a
        # track read at 0 forever (the slice before this one). The frame
        # counter advances either way — it is the clock the curves read.
        clock_before = float(last.get("clock") or 0.0)
        clock_after = float(after_probe.get("clock") or 0.0)
        code, line = verdict_clock(clock_before, clock_after)
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
        track_before = last.get("track") or []
        track_after = after_probe.get("track") or []
        code, line = verdict_track(
            int(last.get("trackCount") or 0), track_before, track_after
        )
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
        # The facts about the file that arrived, each judged only when the lane
        # asked for it: what base-colour texture it uploaded (or the fallback),
        # how many skin joints it carries, which clip is playing, what the
        # clip's translation channel read at the two samples, and the centre
        # pixel the draw published.
        if apply_expectations(args, last, after_probe) != EXIT_OK:
            return EXIT_FAILED
        return EXIT_OK
    finally:
        # Reap the whole process tree: shirabe spawns Chromium, and a terminate
        # of the parent alone has left orphans behind on this host before.
        try:
            os.killpg(browser.pid, 15)
        except ProcessLookupError:
            pass
        try:
            browser.wait(timeout=10)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(browser.pid, 9)
            except ProcessLookupError:
                pass
            browser.wait()
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
