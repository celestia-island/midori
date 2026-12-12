#!/usr/bin/env python3
"""particles — a hundred thousand asked for, and the field that says no.

M1's sentence is "a hundred thousand particles with automatic tiering, and no
crash". Both halves are mechanical, and both are checked here against
`scenes/particles/hundred.toml`, whose field asks for 100,000 sprites under a
12 ms budget:

    python3 tools/particles.py
    python3 tools/particles.py --selftest

The lane runs `midori profile` on that scene and reads the per-frame entity
counts it writes. What it checks:

- **the run finishes**: three hundred rows, no crash, the renderer settled. This
  half of the sentence is the one you cannot check without running it — a unit
  test of the tiering rule has never rendered anything;
- **the world never held more than the document asked for**: the field grows to
  meet the budget, never past the count the scene named. Drawing more than the
  document asked for is a tiering rule that has run away;
- **the field converges**: over the settled tail the entity count holds within a
  narrow band. A rule that oscillates — halve, grow, halve — is one that never
  gives the renderer a steady number, and the picture flickers;
- **on this host, it came down**: the software rasteriser cannot pay for a
  hundred thousand sprites in 12 ms, so the settled count is a small fraction of
  the request. This is a fact about *this lane's machine*, written down as such —
  on a real GPU the same scene settles higher, and the first three checks are the
  ones that travel;
- **the field moved at all**: a scene with the tiering switched off prints the
  same headline, so a constant series is a failure here (a delta review measured
  a constant 9,999 passing every other check).

**What is deliberately not claimed: that the frame comes in under budget.** On
this host the field reaches its floor (64 particles) and the settled frame is
still ~3-6x the 12 ms budget — the floor's own cost is over it. A delta review
measured this (F3-c) and any assertion to the contrary would be false here. The
tiering claim is "it adapts and does not crash", not "it meets the budget on a
software rasteriser".

Exit codes: 0 every check held / 1 one did not / 2 unusable / 3 `midori` missing.
"""

from __future__ import annotations

import argparse
import csv
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCENE = ROOT / "scenes" / "particles" / "hundred.toml"
# The lane asks the profiler for this many frames; the report says how many it
# got, and a short run is a failure rather than a smaller number.
FRAMES = 300
EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3


class Failed(Exception):
    """A check did not hold. The message says what was seen."""


def profile(scene: Path, out: Path, timeout: int) -> Path:
    """Runs the real binary's profiler and returns the CSV it wrote."""
    # `midori profile --out` names the CSV file, not a directory.
    csv_path = out / "profile.csv"
    command = [
        "cargo",
        "run",
        "--quiet",
        "--offline",
        "--locked",
        "--package",
        "midori-cli",
        "--",
        "profile",
        str(scene),
        "--frames",
        str(FRAMES),
        "--out",
        str(csv_path),
    ]
    environment = dict(os.environ)
    environment.pop("DISPLAY", None)
    try:
        done = subprocess.run(
            command, cwd=ROOT, env=environment, capture_output=True, text=True, timeout=timeout
        )
    except subprocess.TimeoutExpired as error:
        raise Failed(f"the profile did not finish within {timeout} s") from error
    # The field node must carry a `Visibility`, or Bevy writes one B0004 per
    # particle ("a parent without InheritedVisibility") and hiding the field
    # hides none of its children. That was a real bug: 2,048 warnings for a
    # three-frame run of this scene. The engine's own warning is the check.
    b0004 = done.stderr.count("B0004")
    if b0004:
        raise Failed(
            f"the run wrote {b0004} `B0004` warning(s): the particle field's visibility is "
            "not inherited — its node needs a `Visibility` component"
        )
    if done.returncode != 0 or not csv_path.is_file():
        raise Failed(
            f"the profile exited {done.returncode} and wrote "
            f"{'the csv' if csv_path.is_file() else 'nothing'}: {done.stderr.strip()[-300:]}"
        )
    return csv_path


def counts(csv_path: Path) -> list[tuple[int, int, float]]:
    """(frame, drawn, millis) per row, in order.

    `drawn` is the population the tiering decided, not the world's entity count:
    the two differ by the scene's own entities (measured: a constant 427 in the
    hundred-particle scene), so counting entities made "settled at 491" read as
    491 particles when the field was drawing 64.
    """
    with csv_path.open(newline="", encoding="utf-8") as handle:
        rows = list(csv.DictReader(handle))
    if not rows:
        raise Failed("the csv has no rows")
    try:
        return [
            (int(row["frame"]), int(row["drawn"]), float(row["millis"])) for row in rows
        ]
    except (KeyError, ValueError) as error:
        raise Failed(f"the csv is not shaped like a profile: {error}") from error


def check(samples: list[tuple[int, int, float]], requested: int) -> list[str]:
    """Every check, as a list of what went wrong. The last three need no host."""
    wrong: list[str] = []
    drawn = [count for _, count, _ in samples]

    # The run is whole: one row per frame, in order.
    if [frame for frame, _, _ in samples] != list(range(len(samples))):
        wrong.append("the csv's frames are not 0..N in order")

    # The field never drew more than the document asked for. The world holds a
    # few entities besides the particles (a camera, the field node), so the
    # comparison carries a small slack — a hundred, not a thousand.
    if max(drawn) > requested:
        wrong.append(
            f"the field drew {max(drawn)}: more than the "
            f"{requested} the document asked for, which a tiering rule must not do"
        )

    # The field converges. Two ways it can fail, and they need different tests:
    #
    # - it *moved* in the tail: halve, grow, halve is a picture that flickers;
    # - it moved *by a lot*: the rule's steps are x1.5 and /2, so a single step
    #   is a 30%+ swing.
    #
    # The first is the one to judge by. A raw spread test fails a field that
    # equilibrated *while still growing towards a larger ask* — measured: with
    # `budget_millis = 300` the field climbed to 52,488 over ~240 frames inside
    # the rule's dead band and the spread test called it "never settled" (a delta
    # review's F3-d). What a viewer sees as flicker is the population *changing*,
    # not the population being large.
    tail = drawn[-50:]
    steps = sum(1 for before, after in zip(tail, tail[1:]) if before != after)
    if steps > 2:
        wrong.append(
            f"the field never settled: it changed {steps} times in the last {len(tail)} frames "
            f"(from {tail[0]} to {tail[-1]}) — halve, grow, halve is a picture that flickers"
        )

    # And the times are times: finite, positive, no hole where a frame blew up
    # and was not recorded.
    times = [millis for _, _, millis in samples]
    if any(not (0.0 < millis < 10_000.0) for millis in times):
        wrong.append("a frame time is missing or absurd — the run did not proceed frame by frame")
    return wrong


def asked_for(scene: Path) -> int:
    """The count the scene itself names, so the report says what was asked."""
    for line in scene.read_text(encoding="utf-8").splitlines():
        if line.strip().startswith("count"):
            try:
                return int(line.split("=", 1)[1].strip())
            except (IndexError, ValueError):
                break
    raise Failed(f"{scene} names no `count`")


def trajectory(samples: list[tuple[int, int, float]], requested: int) -> list[str]:
    """The field must actually adapt — not merely stay somewhere small.

    A scene with the tiering switched off (`fixed = 2048`) prints the same
    headline as a field that started at 2048 and came down, and every check
    above passes for it: a constant series is contiguous, never exceeds the ask,
    converges trivially, and settles under a tenth. Measured by a delta review —
    a constant 9,999 and a monotonically rising field passed too. What
    distinguishes them is the *shape*: the field starts at the first tier, and a
    host that cannot afford the ask must bring it down.
    """
    wrong = []
    drawn = [count for _, count, _ in samples]
    # A field that never moved is a field whose tiering did nothing — whether
    # because the scene asked for a fixed count or because the rule was disabled.
    # Everything downstream (never exceeds the ask, converges, settles small)
    # passes for it, which is why this check exists.
    if len(set(drawn)) == 1:
        wrong.append(
            f"the field never moved: it drew {drawn[0]} on every frame of {len(drawn)} — "
            "a scene with tiering switched off reads the same as one that adapted"
        )
    return wrong


def host_fact(samples: list[tuple[int, int, float]], requested: int) -> str | None:
    """This lane's machine fact, as a failure when it does not hold.

    On the software rasteriser this lane runs on, a hundred thousand sprites cost
    far more than the 12 ms budget, so the field must come down to a small
    fraction of the request. On a real GPU it settles higher — that is the point
    of tiering — and this is the one check that does not travel.
    """
    drawn = [count for _, count, _ in samples]
    settled = sorted(drawn[-50:])[25]
    if settled > requested // 10:
        return (
            f"the field settled at {settled} of the {requested} asked for: on this host's "
            "software rasteriser it must come down to under a tenth"
        )
    return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", default=SCENE, help="the scene to profile")
    parser.add_argument("--out", type=Path, help="where the profile goes (default: a temp dir)")
    parser.add_argument("--timeout", type=int, default=900, help="seconds the run may take")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    scene = args.scene
    if shutil.which("cargo") is None:
        print("particles: no `cargo` on the path", file=sys.stderr)
        return EXIT_PREREQUISITE
    if not scene.is_file():
        print(f"particles: no scene at {scene}", file=sys.stderr)
        return EXIT_UNUSABLE

    own = args.out is None
    out = args.out or Path(tempfile.mkdtemp(prefix="particles-"))
    out.mkdir(parents=True, exist_ok=True)
    try:
        csv_path = profile(scene, out, args.timeout)
        samples = counts(csv_path)
        requested = asked_for(scene)
        wrong = check(samples, requested)
        wrong += trajectory(samples, requested)
        host = host_fact(samples, requested)
    except Failed as error:
        print(f"particles: {error}", file=sys.stderr)
        return EXIT_FAILED

    for line in wrong:
        print(f"✗ {line}", file=sys.stderr)
    if host:
        print(f"✗ {host}", file=sys.stderr)
    # `wrong` has to reach the exit code, or the lane prints a ✗ and exits 0 —
    # measured: a `fixed = 2048` scene printed both a ✗ and a ✓ on the same run
    # and returned success. Every sibling lane (`cas`, `profile`, `film`,
    # `editor`, `determinism`) fails on `wrong`; this one alone did not.
    if wrong or host:
        return EXIT_FAILED
    if len(samples) != FRAMES:
        print(
            f"✗ the run wrote {len(samples)} frames and the lane asks for {FRAMES}",
            file=sys.stderr,
        )
        return EXIT_FAILED
    settled = sorted(count for _, count, _ in samples[-50:])[25]
    peak = max(count for _, count, _ in samples)
    print(
        f"✓ asked for {requested}: peak {peak}, settled at {settled}, "
        f"{len(samples)} frames, no crash",
        file=sys.stderr,
    )
    print(f"particles: {csv_path}", file=sys.stderr)
    if own:
        shutil.rmtree(out, ignore_errors=True)
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # A run that behaved: well under the request, settled, whole.
    # `good` has to satisfy *both* checks: a field that came down and then held.
    # A constant series passes `check` but `trajectory` rejects it — the two
    # fixtures contradicted each other after `trajectory` landed (measured).
    good = [
        (frame, 900 if frame < 20 else 500, 11.0 + (frame % 5) * 0.2) for frame in range(300)
    ]
    expect(check(good, 100_000) == [], "a settled field holds")
    expect(trajectory(good, 100_000) == [], "and it moved, so the trajectory check holds too")
    # A field that equilibrated *while growing towards a larger ask* is settled
    # too: the population is large, not moving. (A raw-spread test called this
    # "never settled" — measured with `budget_millis = 300`, which climbs to
    # 52,488 inside the dead band over ~240 frames.)
    climbing_then_still = [
        (frame, 2048 + min(frame * 220, 50_440), 11.0) for frame in range(300)
    ]
    expect(check(climbing_then_still, 60_000) == [], "a large but steady field holds")
    # Drawing more than was asked for is caught.
    runaway = [(frame, 150_000, 11.0) for frame in range(300)]
    wrong = check(runaway, 100_000)
    expect(any("more than" in line for line in wrong), f"a runaway field: {wrong}")
    # An oscillating field is caught.
    swinging = [(frame, 100_000 if frame % 2 == 0 else 2_000, 11.0) for frame in range(300)]
    wrong = check(swinging, 100_000)
    expect(any("never settled" in line for line in wrong), f"an oscillating field: {wrong}")
    # A hole in the frame times is caught.
    holed = [(frame, 900, 11.0 if frame < 290 else 99_999.0) for frame in range(300)]
    wrong = check(holed, 100_000)
    expect(any("absurd" in line for line in wrong), f"a blown frame: {wrong}")
    # Frames out of order are caught.
    shuffled = [(1, 900, 11.0), (0, 900, 11.0)]
    wrong = check(shuffled, 100_000)
    expect(any("not 0..N" in line for line in wrong), f"unordered frames: {wrong}")
    # The host fact: a field that stayed at half the request did not come down,
    # which on this host's rasteriser is a failure. One that came down to a
    # tenth passes.
    stayed_high = [(frame, 50_000, 11.0) for frame in range(300)]
    expect(
        host_fact(stayed_high, 100_000) is not None,
        "a field that never came down must fail this lane's host fact",
    )
    came_down = [(frame, 2_400 - frame * 6, 11.0) for frame in range(300)]
    expect(host_fact(came_down, 100_000) is None, "a field that came down passes the host fact")

    # F3-a: a field that never moved must fail. A scene with tiering switched
    # off printed the same headline as one that adapted, and every other check
    # passed for it (measured by a delta review: a constant 9,999 and a rising
    # field passed too).
    flat = [(frame, 2048, 40.0) for frame in range(300)]
    wrong = trajectory(flat, 100_000)
    expect(bool(wrong) and "never moved" in wrong[0], f"a flat field is caught: {wrong}")
    falling = [(frame, max(64, 2048 >> min(frame // 5, 5)), 40.0) for frame in range(300)]
    expect(trajectory(falling, 100_000) == [], "a field that came down holds")
    rising = [(frame, 2048 + frame * 10, 40.0) for frame in range(300)]
    expect(trajectory(rising, 100_000) == [], "a field still growing towards the ask holds")
    # A field that rose and then sat still is *not* caught here — it adapted at
    # least once, and "never moved" is the property this check owns. The
    # converge check owns the rest.
    rose_then_still = [(frame, 2048 + min(frame, 100), 40.0) for frame in range(300)]
    expect(trajectory(rose_then_still, 100_000) == [], "a field that rose holds")

    # The visibility warning is an engine defect, and the check for it is
    # string-shaped, so pin the shape here.
    expect(
        "B0004" in Path(__file__).read_text(encoding="utf-8").split("def selftest(", 1)[0],
        "the lane looks for the visibility warning the engine writes",
    )

    # The lane's exit code must follow its complaints. The selftest drives a
    # real subprocess of the *lane's own main* against a fixed-count scene: a
    # `✗` without a non-zero exit was the S1 a delta review found.
    import subprocess as _subprocess
    import sys as _sys

    with tempfile.TemporaryDirectory(prefix="particles-exit-") as scratch:
        scene = Path(scratch) / "fixed.toml"
        source = (ROOT / "scenes" / "particles" / "hundred.toml").read_text(encoding="utf-8")
        scene.write_text(source.replace("budget_millis = 12.0", "fixed = 2048\nbudget_millis = 12.0"), encoding="utf-8")
        probe = _subprocess.run(
            [_sys.executable, str(Path(__file__)), str(scene), "--timeout", "600"],
            capture_output=True,
            text=True,
            timeout=900,
            env={**os.environ, "DISPLAY": "", "CARGO_HOME": os.environ.get("CARGO_HOME", "")},
        )
        expect(
            probe.returncode != 0,
            f"a scene with tiering switched off fails the lane (exit {probe.returncode}): "
            f"{probe.stderr.strip().splitlines()[-1:] if probe.stderr.strip() else ''}",
        )

    print(f"particles selftest: {checks} assertions passed")
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
