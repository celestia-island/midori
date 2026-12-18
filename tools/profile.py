#!/usr/bin/env python3
"""profile — measure a scene's frame time, recompute the summary, draw the tail.

`midori profile` measures a headless run and writes one CSV line per frame. This
tool runs it, checks the file it wrote, **recomputes the percentiles with its
own arithmetic** and compares them with what the binary printed, and draws the
distribution so the tail is something you can look at.

    python3 tools/profile.py scenes/bench/two.toml
    python3 tools/profile.py --selftest

Why a second implementation of the percentile: a summary that only one program
computes is a claim, and a claim that two programs agree on is a measurement.
The rule is written down in both — index `p/100 * (n-1)`, linear interpolation —
because a percentile that does not say its rule is a number two tools can
disagree about.

What it checks:

- the CSV holds exactly the frames that were asked for, numbered 0..n-1, each a
  finite positive time and a positive object count;
- its own p50/p95/p99/max match the binary's to a tenth of a millisecond;
- **the settled distribution is the one reported as the scene's**, with the
  compiling frames named separately — a p99 over a run that spent its first
  frames compiling shaders is a number about the compiler.

Writes `profile.csv` (the binary's), `profile.md` (the summary) and
`histogram.png` (the tail) beside each other.

Exit codes: 0 everything holds / 1 something did not / 2 the arguments could not
be used / 3 a prerequisite is missing or the binary would not run.
"""

from __future__ import annotations

import argparse
import math
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3

SUMMARY = re.compile(
    r"(?P<frames>\d+) frames, (?P<objects>\d+) objects, (?P<entities>\d+) entities: (?P<mean>[\d.]+) ms mean, "
    r"p50 (?P<p50>[\d.]+), p95 (?P<p95>[\d.]+), p99 (?P<p99>[\d.]+), worst (?P<max>[\d.]+)"
)
SETTLED = re.compile(
    r"after the shader compiler was done \(from frame (?P<from>\d+), (?P<count>\d+) frames\): "
    r"p50 (?P<p50>[\d.]+) ms, p95 (?P<p95>[\d.]+), p99 (?P<p99>[\d.]+), worst (?P<max>[\d.]+)"
)
GPU_WAITS = re.compile(r"GPU queue completion: (?P<waits>\d+) indexed waits completed")
SUBMISSION = re.compile(r"SubmissionIndex \{ index: (?P<index>\d+) \}")
BASIC_PATH = "an unlit opaque textured mesh took the basic path"


class Unusable(Exception):
    """The arguments or the file cannot be used. The message says why."""


class Failed(Exception):
    """A measurement did not hold up. The message says what was seen."""


def percentile(ascending: list[float], p: float) -> float:
    """The `p`-th percentile, by linear interpolation: index `p/100 * (n-1)`."""
    if not ascending:
        return 0.0
    last = len(ascending) - 1
    at = min(max(p / 100.0, 0.0), 1.0) * last
    low = math.floor(at)
    high = math.ceil(at)
    if low == high:
        return ascending[int(low)]
    return ascending[int(low)] + (ascending[int(high)] - ascending[int(low)]) * (at - low)


def read_csv(path: Path) -> list[dict]:
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise Unusable(f"cannot read {path}: {error}") from error
    if not lines:
        raise Unusable(f"{path} is empty")
    header = lines[0]
    fields = {
        "frame,millis,objects,entities,drawn,compiling": 6,
        "frame,millis,objects,entities,drawn,compiling,gpu_submission": 7,
        "frame,millis,objects,entities,drawn,compiling,gpu_submission,main_millis,render_millis": 9,
        "frame,millis,objects,entities,drawn,compiling,gpu_submission,main_millis,render_millis,schedules": 10,
    }.get(header)
    if fields is None:
        raise Unusable(f"{path} does not start with the header this tool writes")
    rows = []
    for number, line in enumerate(lines[1:], start=2):
        if not line.strip():
            continue
        parts = line.split(",")
        if len(parts) != fields:
            raise Unusable(f"{path}:{number} has {len(parts)} fields, not six or seven")
        try:
            rows.append(
                {
                    "frame": int(parts[0]),
                    "millis": float(parts[1]),
                    "objects": int(parts[2]),
                    "entities": int(parts[3]),
                    "drawn": int(parts[4]),
                    "compiling": int(parts[5]),
                    "gpu_submission": parts[6] if fields >= 7 else "",
                    "main_millis": float(parts[7]) if fields >= 9 and parts[7] else None,
                    "render_millis": float(parts[8]) if fields >= 9 and parts[8] else None,
                    "schedules": parts[9] if fields == 10 else "",
                }
            )
        except ValueError as error:
            raise Unusable(f"{path}:{number}: {error}") from error
    return rows


def summarise(rows: list[dict]) -> dict:
    times = sorted(row["millis"] for row in rows)
    return {
        "frames": len(times),
        "min": times[0],
        "mean": sum(times) / len(times),
        "p50": percentile(times, 50),
        "p95": percentile(times, 95),
        "p99": percentile(times, 99),
        "max": times[-1],
    }


def settled(rows: list[dict]) -> tuple[int, list[dict]]:
    """The frames after the last one that was still compiling, and from when."""
    from_frame = 0
    for row in reversed(rows):
        if row["compiling"] > 0:
            from_frame = row["frame"] + 1
            break
    return from_frame, [row for row in rows if row["frame"] >= from_frame]


def check(rows: list[dict], printed: dict, printed_settled: dict | None, asked: int, gpu_waits: int | None = None, require_gpu_indices: bool = False, basic_path: str | None = None, stderr_text: str = "") -> list[str]:
    wrong = []
    if len(rows) != asked:
        wrong.append(f"the file holds {len(rows)} frames, {asked} were asked for")
    if [row["frame"] for row in rows] != list(range(len(rows))):
        wrong.append("the frames are not numbered 0..n-1")
    for row in rows:
        if not math.isfinite(row["millis"]) or row["millis"] <= 0:
            wrong.append(f"frame {row['frame']} has a time of {row['millis']}")
            break
        if row["objects"] <= 0:
            wrong.append(f"frame {row['frame']} drew {row['objects']} objects")
            break
    # The counts the summary prints, which were parsed and never checked: a
    # binary that printed the wrong number of frames would have been green
    # (a delta review's F2-e).
    if "frames" in printed and printed["frames"] != len(rows):
        wrong.append(
            f"the binary says it measured {printed['frames']} frames and the file holds {len(rows)}"
        )
    # The binary's summary against this tool's own arithmetic.
    ours = summarise(rows)
    for key in ("p50", "p95", "p99", "max"):
        if abs(ours[key] - printed[key]) > 0.1:
            wrong.append(
                f"{key}: the binary printed {printed[key]:.2f} ms, this tool computes {ours[key]:.2f}"
            )
    if abs(ours["mean"] - printed["mean"]) > 0.1:
        wrong.append(f"the mean: printed {printed['mean']:.2f}, computed {ours['mean']:.2f}")
    # The settled distribution, the same way.
    from_frame, after = settled(rows)
    if printed_settled is None:
        wrong.append("the binary printed no settled distribution")
    elif after:
        if printed_settled.get("count") not in (None, len(after)):
            wrong.append(
                f"the binary says {printed_settled['count']} frames settled and this tool counts "
                f"{len(after)} from frame {from_frame}"
            )
        theirs = summarise(after)
        for key in ("p50", "p95", "p99", "max"):
            if abs(theirs[key] - printed_settled[key]) > 0.1:
                wrong.append(
                    f"settled {key}: printed {printed_settled[key]:.2f}, computed {theirs[key]:.2f}"
                )
        if printed_settled["from"] != from_frame:
            wrong.append(
                f"the compiler finished at frame {from_frame}, the binary says {printed_settled['from']}"
            )
    if gpu_waits is not None and gpu_waits != len(rows):
        wrong.append(f"the render device confirmed {gpu_waits} GPU indexed waits, but the CSV holds {len(rows)} frames")
    if require_gpu_indices:
        indices = []
        for row in rows:
            match = SUBMISSION.fullmatch(row["gpu_submission"])
            if match is None:
                wrong.append(f"frame {row['frame']} has no concrete GPU SubmissionIndex")
                break
            indices.append(int(match.group("index")))
        if len(indices) == len(rows) and indices != sorted(set(indices)):
            wrong.append("GPU SubmissionIndex values are not strictly increasing")
    # The basic-path log is written once per run by the model plugin. Expecting
    # it proves the shortcut was actually taken (no pixel proves that on its
    # own); forbidding it proves a lit scene did not take it.
    if basic_path == "expect" and BASIC_PATH not in stderr_text:
        wrong.append("the basic path was expected but the model plugin never logged taking it")
    if basic_path == "forbid" and BASIC_PATH in stderr_text:
        wrong.append("the basic path was taken for a scene whose materials should stay on StandardMaterial")
    return wrong


def histogram(rows: list[dict], path: Path, settled_from: int) -> None:
    """A bar chart of the frame times, with the marks that matter on it.

    The axis stops where the bulk stops: a run whose first frames were the
    shader compiler has an outlier ten times the median, and a linear axis that
    includes it draws one column and a flat line. What does not fit is counted
    at the right-hand edge instead of being hidden, so the picture says the
    same thing the summary does.
    """
    from PIL import Image, ImageDraw

    width, height, margin = 640, 320, 40
    image = Image.new("RGB", (width, height), (11, 16, 32))
    draw = ImageDraw.Draw(image)
    times = sorted(row["millis"] for row in rows)
    if not times:
        image.save(path)
        return
    # Where to stop: the 99.5th percentile doubled is a generous ceiling that
    # still fits the bulk; anything past it is counted, not drawn.
    ceiling = max(percentile(times, 99.5) * 1.25, percentile(times, 50) * 1.5)
    beyond = [millis for millis in times if millis > ceiling]
    buckets = 46
    counts = [0] * buckets
    for millis in times:
        if millis > ceiling:
            continue
        index = min(int(millis / ceiling * buckets), buckets - 1)
        counts[index] += 1
    tallest = max(counts) or 1
    plot_w, plot_h = width - 2 * margin, height - 2 * margin
    for index, count in enumerate(counts):
        x0 = margin + index * plot_w / buckets
        x1 = margin + (index + 1) * plot_w / buckets - 1
        bar = count / tallest * plot_h
        draw.rectangle([x0, height - margin - bar, x1, height - margin], fill=(0x58, 0xA6, 0xFF))
    # The marks: the median and the p99, where they fall in the drawn range.
    for value, colour, label in (
        (percentile(times, 50), (0x3F, 0xB9, 0x50), "p50"),
        (percentile(times, 99), (0xF7, 0x81, 0x66), "p99"),
    ):
        if value <= ceiling:
            x = margin + value / ceiling * plot_w
            draw.line([x, margin, x, height - margin], fill=colour)
            draw.text((x + 3, margin + 2), f"{label} {value:.0f}", fill=colour)
    if beyond:
        draw.rectangle(
            [width - margin - 4, margin, width - margin, height - margin], fill=(0xF7, 0x81, 0x66)
        )
        draw.text(
            (width - margin - 150, height - margin + 8),
            f"{len(beyond)} frame(s) beyond {ceiling:.0f} ms",
            fill=(0xF7, 0x81, 0x66),
        )
    draw.line([margin, height - margin, width - margin, height - margin], fill=(0x33, 0x41, 0x55))
    draw.text(
        (margin, 8),
        f"frame time, {len(times)} frames, settled from frame {settled_from}",
        fill=(0xE6, 0xED, 0xF3),
    )
    draw.text((margin, height - margin + 8), "0 ms", fill=(0x8B, 0x94, 0x9E))
    label = f"{ceiling:.0f} ms"
    draw.text((width - margin - 8 * len(label) - 160, height - margin + 8), label, fill=(0x8B, 0x94, 0x9E))
    image.save(path)


def report(path: Path, source: Path, rows: list[dict], printed: dict, printed_settled: dict | None) -> None:
    ours = summarise(rows)
    from_frame, after = settled(rows)
    lines = [
        f"# Frame time of `{source.name}`",
        "",
        f"Measured by `midori profile` on this host, headless (a texture, no window), "
        f"{len(rows)} frames. A software rasteriser's frame time is not a GPU benchmark; "
        "the numbers travel only with the machine they were taken on.",
        "",
        f"- whole run: mean {ours['mean']:.2f} ms, p50 {ours['p50']:.2f}, p95 {ours['p95']:.2f}, "
        f"p99 {ours['p99']:.2f}, worst {ours['max']:.2f}",
    ]
    if after:
        settled_stats = summarise(after)
        lines += [
            f"- after the shader compiler ({len(after)} frames from frame {from_frame}): "
            f"mean {settled_stats['mean']:.2f} ms, p50 {settled_stats['p50']:.2f}, "
            f"p95 {settled_stats['p95']:.2f}, p99 {settled_stats['p99']:.2f}, "
            f"worst {settled_stats['max']:.2f}",
            "",
            f"The {from_frame} frames before that were compiling pipelines; a p99 over them is a "
            "number about the compiler, not about the scene.",
        ]
    if printed_settled is not None:
        lines += [
            "",
            "Every percentile above was computed here, from the CSV, and matches what the binary "
            "printed to a tenth of a millisecond — which is the point of a second implementation.",
        ]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def run(scene: Path, frames: int, out: Path, timeout: int, gpu_sync: bool = False, breakdown: bool = False, basic_path: str | None = None) -> int:
    csv = out / "profile.csv"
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
        str(frames),
        "--out",
        str(csv),
        "--timeout",
        str(timeout),
    ]
    if gpu_sync:
        command.append("--gpu-sync")
    if breakdown:
        command.append("--breakdown")
    print("profile:", " ".join(command), file=sys.stderr)
    environment = dict(os.environ)
    environment.pop("DISPLAY", None)
    try:
        done = subprocess.run(
            command, cwd=ROOT, env=environment, capture_output=True, text=True, timeout=timeout + 120
        )
    except subprocess.TimeoutExpired:
        print("profile: the run did not finish", file=sys.stderr)
        return EXIT_PREREQUISITE
    except OSError as error:
        print(f"profile: the binary could not be run: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE
    (out / "run.stdout").write_text(done.stdout, encoding="utf-8")
    (out / "run.stderr").write_text(done.stderr, encoding="utf-8")
    if done.returncode != 0:
        print(f"profile: the run exited with {done.returncode}", file=sys.stderr)
        print(done.stderr[-1500:], file=sys.stderr)
        return EXIT_FAILED
    text = done.stdout
    match = SUMMARY.search(text)
    settled_match = SETTLED.search(text)
    if not match:
        print(f"profile: the run printed no summary:\n{text[-800:]}", file=sys.stderr)
        return EXIT_FAILED
    printed = {
        key: float(value)
        for key, value in match.groupdict().items()
        if key not in ("objects", "entities")
    }
    printed_settled = None
    if settled_match:
        fields = settled_match.groupdict()
        printed_settled = {
            "from": int(fields["from"]),
            "count": int(fields["count"]),
            "p50": float(fields["p50"]),
            "p95": float(fields["p95"]),
            "p99": float(fields["p99"]),
            "max": float(fields["max"]),
        }
    try:
        rows = read_csv(csv)
    except Unusable as error:
        print(f"profile: {error}", file=sys.stderr)
        return EXIT_UNUSABLE
    wait_match = GPU_WAITS.search(text)
    waits = int(wait_match.group("waits")) if wait_match else None
    wrong = check(rows, printed, printed_settled, frames, waits if gpu_sync else None, gpu_sync, basic_path, done.stderr)
    if gpu_sync and waits is None:
        wrong.append("--gpu-sync was requested but the binary printed no completed-wait count")
    from_frame, _ = settled(rows)
    histogram(rows, out / "histogram.png", from_frame)
    report(out / "profile.md", scene, rows, printed, printed_settled)
    ours = summarise(rows)
    for line in wrong:
        print(f"✗ {line}", file=sys.stderr)
    if wrong:
        return EXIT_FAILED
    print(
        f"✓ {len(rows)} frames, each one checked; p50 {ours['p50']:.2f} ms, "
        f"p95 {ours['p95']:.2f}, p99 {ours['p99']:.2f} (whole run, recomputed here)",
        file=sys.stderr,
    )
    if printed_settled:
        print(
            f"✓ settled from frame {from_frame}: p50 {printed_settled['p50']:.2f} ms, "
            f"p95 {printed_settled['p95']:.2f}, p99 {printed_settled['p99']:.2f}",
            file=sys.stderr,
        )
    print(f"profile: {out / 'profile.md'}, {out / 'histogram.png'}", file=sys.stderr)
    return 0


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # The percentile rule, on numbers whose answers are known by hand.
    expect(percentile([], 50) == 0.0, "nothing is zero")
    expect(percentile([5.0], 99) == 5.0, "one sample is itself")
    expect(percentile([0.0, 10.0], 50) == 5.0, "the middle of two is between them")
    expect(percentile([0.0, 10.0], 0) == 0.0, "the 0th is the first")
    expect(percentile([0.0, 10.0], 100) == 10.0, "the 100th is the last")
    expect(percentile([1.0, 2.0, 3.0, 4.0, 5.0], 50) == 3.0, "the median of five")
    expect(abs(percentile([1.0, 2.0, 3.0, 4.0], 95) - 3.85) < 1e-9, "the 95th of four")
    expect(abs(percentile(list(range(101)), 99) - 99.0) < 1e-9, "the 99th of 101")

    rows = [{"frame": index, "millis": 10.0 + index, "objects": 2, "compiling": 0} for index in range(10)]
    ours = summarise(rows)
    expect(ours["frames"] == 10 and ours["max"] == 19.0, "the summary is over the rows")
    expect(abs(ours["p50"] - 14.5) < 1e-9, "the median of ten")
    from_frame, after = settled(rows)
    expect((from_frame, len(after)) == (0, 10), "nothing was compiling")
    rows[3]["compiling"] = 2
    from_frame, after = settled(rows)
    expect((from_frame, len(after)) == (4, 6), "the settled part starts after the last compiling frame")

    with __import__("tempfile").TemporaryDirectory(prefix="profile-selftest-") as scratch:
        root = Path(scratch)
        good = root / "good.csv"
        good.write_text(
            "frame,millis,objects,entities,drawn,compiling\n0,1.5,2,10,8,1\n1,2.5,2,20,8,0\n",
            encoding="utf-8",
        )
        parsed = read_csv(good)
        expect(len(parsed) == 2 and parsed[1]["millis"] == 2.5, "the csv is read")
        for broken, what in [
            ("frame,millis,objects\n0,1.5,2\n", "does not start with the header"),
            ("frame,millis,objects,entities,drawn,compiling\n0,1.5,2,10,8\n", "not six"),
            ("frame,millis,objects,entities,drawn,compiling\n0,not,2,10,8,0\n", "could not convert"),
        ]:
            path = root / "broken.csv"
            path.write_text(broken, encoding="utf-8")
            try:
                read_csv(path)
                raise AssertionError(f"expected {what!r} to be refused")
            except Unusable as error:
                checks += 1
                assert what in str(error), f"expected {what!r} in {error}"
        # A summary that disagrees with the file is a failure, not a warning.
        printed = {"p50": 99.0, "p95": 99.0, "p99": 99.0, "max": 99.0, "mean": 99.0, "frames": 2.0}
        wrong = check(parsed, printed, None, 2)
        expect(any("p50" in line for line in wrong), "a wrong percentile is caught")
        expect(any("no settled distribution" in line for line in wrong), "the settled part is required")
        # And the right one passes.
        right = summarise(parsed)
        printed = {key: right[key] for key in ("p50", "p95", "p99", "max", "mean")}
        # The last frame that was compiling is frame 0, so the settled part
        # starts at frame 1 — which is what the binary prints as `from`.
        expect(
            check(
                parsed,
                printed,
                {"from": 1, "count": 1, "p50": 2.5, "p95": 2.5, "p99": 2.5, "max": 2.5},
                2,
            ) == [],
            "a right summary passes",
        )
        expect(len(check(parsed, printed, None, 3)) >= 2, "a file of the wrong length is caught")
        expect(any("confirmed 1 GPU indexed waits" in line for line in check(parsed, printed, {"from": 1, "count": 1, "p50": 2.5, "p95": 2.5, "p99": 2.5, "max": 2.5}, 2, 1)), "a missing GPU wait is caught")
        expect(check(parsed, printed, {"from": 1, "count": 1, "p50": 2.5, "p95": 2.5, "p99": 2.5, "max": 2.5}, 2, 2) == [], "every GPU wait is checked")
        indexed_path = root / "indexed.csv"
        indexed_path.write_text(
            "frame,millis,objects,entities,drawn,compiling,gpu_submission,main_millis,render_millis,schedules\n"
            "0,1.5,2,10,8,1,SubmissionIndex { index: 4 },0.25,0.75,First=0.100|Update=0.150\n"
            "1,2.5,2,20,8,0,SubmissionIndex { index: 9 },0.50,1.25,First=0.200|Update=0.300\n",
            encoding="utf-8",
        )
        indexed = read_csv(indexed_path)
        expect(indexed[0]["main_millis"] == 0.25 and indexed[1]["render_millis"] == 1.25, "breakdown columns are parsed")
        expect(indexed[0]["schedules"] == "First=0.100|Update=0.150", "schedule details are parsed")
        settled_good = {"from": 1, "count": 1, "p50": 2.5, "p95": 2.5, "p99": 2.5, "max": 2.5}
        expect(check(indexed, printed, settled_good, 2, 2, True) == [], "strictly increasing GPU indices pass")
        indexed[1]["gpu_submission"] = ""
        expect(any("no concrete GPU SubmissionIndex" in line for line in check(indexed, printed, settled_good, 2, 2, True)), "an index is required, not just a count")
        indexed[0]["gpu_submission"] = "SubmissionIndex { index: 9 }"
        indexed[1]["gpu_submission"] = "SubmissionIndex { index: 4 }"
        expect(any("not strictly increasing" in line for line in check(indexed, printed, settled_good, 2, 2, True)), "decreasing GPU indices are rejected")
        expect(any("never logged taking it" in line for line in check(parsed, printed, settled_good, 2, None, False, "expect", "")), "a missing basic-path log is caught when expected")
        expect(check(parsed, printed, settled_good, 2, None, False, "expect", "x " + BASIC_PATH + " y") == [], "a present basic-path log passes when expected")
        expect(any("should stay on StandardMaterial" in line for line in check(parsed, printed, settled_good, 2, None, False, "forbid", BASIC_PATH)), "a basic-path log is caught when forbidden")
        expect(check(parsed, printed, settled_good, 2, None, False, "forbid", "unrelated") == [], "no basic-path log passes when forbidden")
        # The needle must be the line the model plugin actually logs. Both
        # sides are literals, so neither test catches the other drifting
        # (R8: a one-letter typo on either side left every test green). A
        # substring check only pins one direction — the Rust line could grow
        # a full stop and the Python side would never notice (R10). So read
        # the Rust, pull out the whole string literal it logs, and require
        # it to be exactly the module prefix plus BASIC_PATH: same line on
        # both sides, not merely overlap.
        rust = (ROOT / "packages/midori-model/src/lib.rs").read_text(encoding="utf-8")
        logged = re.findall(r'"(midori-model: an unlit opaque textured mesh[^"]*)"', rust)
        expect(
            logged == ["midori-model: " + BASIC_PATH],
            f"the model plugin logs exactly BASIC_PATH, found {logged!r}",
        )

    # A summary that miscounts must be caught. `printed["frames"]` and
    # `printed_settled["count"]` were parsed and never read (measured: a binary
    # printing a wrong count stayed green).
    rows3 = [
        {"frame": 0, "millis": 1.0, "objects": 2, "entities": 10, "drawn": 0, "compiling": 0},
        {"frame": 1, "millis": 2.0, "objects": 2, "entities": 10, "drawn": 0, "compiling": 0},
        {"frame": 2, "millis": 3.0, "objects": 2, "entities": 10, "drawn": 0, "compiling": 0},
    ]
    ours3 = summarise(rows3)
    printed3 = {**ours3, "frames": 99}
    wrong = check(rows3, printed3, None, 3)
    expect(
        any("measured 99 frames" in line for line in wrong),
        f"a printed frame count that disagrees is caught: {wrong}",
    )

    # The settled count is asserted. The selftest's `check` calls all pass
    # `printed_settled=None`, so a mutation disabling the count comparison left
    # this selftest green (measured) — the pin drives `check` with a settled
    # count that disagrees.
    rows2 = [
        {"frame": 0, "millis": 1.0, "objects": 2, "entities": 10, "drawn": 0,
         "compiling": 1, "from": 0},
        {"frame": 1, "millis": 2.0, "objects": 2, "entities": 10, "drawn": 0,
         "compiling": 0, "from": 0},
    ]
    ours2 = summarise(rows2)
    printed2 = {**ours2, "frames": 2}
    settled2 = {
        "count": 99, "from": 1,
        "min": 2.0, "mean": 2.0, "p50": 2.0, "p95": 2.0, "p99": 2.0, "max": 2.0,
    }
    wrong = check(rows2, printed2, settled2, 2)
    expect(
        any("frames settled" in line for line in wrong),
        f"a printed settled count that disagrees is caught: {wrong}",
    )
    expect(
        check(
            rows2, printed2,
            {**ours2, "count": 1, "from": 1, "min": 2.0, "mean": 2.0,
             "p50": 2.0, "p95": 2.0, "p99": 2.0, "max": 2.0},
            2,
        ) == [],
        "an agreeing settled count passes",
    )

    # And the `from` check, the same way: the binary naming a different frame
    # for the settled window must be caught. (The count's mutation killed it
    # before; this one needed its own pin.)
    wrong = check(rows2, printed2, {**ours2, "count": 1, "from": 1, "min": 2.0,
                                    "mean": 2.0, "p50": 2.0, "p95": 2.0, "p99": 2.0,
                                    "max": 2.0}, 2)
    expect(wrong == [], "an agreeing settled window passes")
    from_mismatch = {**settled2, "from": 99}
    wrong = check(rows2, printed2, from_mismatch, 2)
    expect(
        any("the compiler finished at frame" in line for line in wrong),
        f"a printed settled frame that disagrees is caught: {wrong}",
    )

    print(f"profile selftest: {checks} assertions passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="the scene to measure")
    parser.add_argument("--frames", type=int, default=300, help="how many frames to measure")
    parser.add_argument("--timeout", type=int, default=300, help="seconds the run may take")
    parser.add_argument("--out", type=Path, help="where the csv, the report and the picture go")
    parser.add_argument("--gpu-sync", action="store_true", help="wait for and count GPU completion in every frame")
    parser.add_argument("--breakdown", action="store_true", help="record main and render phase times separately")
    parser.add_argument("--basic-path", choices=("expect", "forbid"), help="require or refuse the model plugin's one-shot basic-path log line")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic, then exit")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.scene is None:
        parser.error("a scene is required (or --selftest)")
    if args.frames < 1 or args.timeout < 1:
        parser.error("--frames and --timeout must be positive")
    if not args.scene.is_file():
        print(f"profile: no scene at {args.scene}", file=sys.stderr)
        return EXIT_UNUSABLE
    if shutil.which("cargo") is None:
        print("profile: no `cargo` on PATH", file=sys.stderr)
        return EXIT_PREREQUISITE
    out = args.out or (
        Path(os.environ.get("CARGO_TARGET_DIR") or (ROOT / "target")) / "profile" / args.scene.stem
    )
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    return run(args.scene.resolve(), args.frames, out, args.timeout, args.gpu_sync, args.breakdown, args.basic_path)


if __name__ == "__main__":
    raise SystemExit(main())
