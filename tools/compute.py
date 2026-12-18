#!/usr/bin/env python3
"""The GPU compute lane: the probe runs on this machine and every tier agrees.

M2 asks for GPU compute "projected at tiers". The projection lives in two
places, and this lane guards both halves of it:

- **The binary** (`packages/midori-compute`) asks the GPU a question in three
  tiers — the whole, the halves, the first quarter — and writes what it
  answered next to what the CPU says. This lane runs it here and refuses
  anything but a clean report: every tier answered, every tier agrees.
- **The reports from the machine with a real GPU** (`node3-*.json`, in the
  report directory) are the other half. This machine's rasteriser is software;
  the 5880 Ada is on node-3, and the comparison between the two is the
  projection. The lane reads those files and checks they are the shape the
  probe writes — same CPU answers as this machine computed, an adapter that is
  not llvmpipe, every tier agreeing — so a report that was edited, truncated,
  or written by a broken probe is red here too.

What the lane does **not** claim: that this machine's throughput means
anything about a GPU's. Its numbers are llvmpipe's, and the report says so.

Usage:
    python3 tools/compute.py                # run the probe here, check the reports
    python3 tools/compute.py --selftest     # the tool's own logic, with negatives
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import statistics
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXIT_OK = 0
EXIT_FAILED = 1
EXIT_PREREQ = 2
# The reports tree the node-3 GPU runs and this lane's stills live in. It is on
# the development host only; MIDORI_REPORTS points the lane at another tree.
REPORTS = Path(os.environ.get("MIDORI_REPORTS", "/mnt/codespace/_reports"))
REPORT_DIR = REPORTS / "midori-m0-visible" / "gpu"
TIERS = ("whole", "halves", "quarter")


class Failed(Exception):
    """What the lane refuses on."""


def binary() -> Path:
    """The probe binary, under the target directory the lanes build into."""
    target = os.environ.get("CARGO_TARGET_DIR") or str(ROOT / "target")
    return Path(target) / "debug" / "midori-compute"


def run_probe(out: Path, elements: int, frames: int, timeout: int, csv_out: Path | None = None) -> dict:
    """Runs the probe here and returns the report it wrote."""
    environment = dict(os.environ)
    environment.pop("DISPLAY", None)
    environment["RUST_LOG"] = "error"
    command = [
        str(binary()),
        "--elements", str(elements),
        "--frames", str(frames),
        "--out", str(out),
    ]
    if csv_out is not None:
        command += ["--csv", str(csv_out)]
    try:
        done = subprocess.run(
            command, cwd=ROOT, env=environment, capture_output=True, text=True, timeout=timeout
        )
    except subprocess.TimeoutExpired as error:
        raise Failed(f"the probe did not finish within {timeout} s") from error
    if done.returncode != 0 or not out.is_file():
        raise Failed(
            f"the probe exited {done.returncode} and wrote "
            f"{'a report' if out.is_file() else 'nothing'}: {done.stderr.strip()[-400:]}"
        )
    return read(out)


def read(path: Path) -> dict:
    """The report at `path`, as the probe wrote it."""
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise Failed(f"{path.name}: {error}") from error


def check_report(report: dict, *, expect_adapter: str | None, source: str) -> list[str]:
    """What is wrong with a report, nothing when it is what the lane wants.

    `expect_adapter` is a substring the adapter name must contain (the local
    run is llvmpipe; the node-3 report must *not* be) or `None` to skip that
    check — the tier and agreement checks still apply.
    """
    wrong: list[str] = []
    adapter = report.get("adapter", "")
    backend = report.get("backend", "")
    if not adapter or adapter == "no adapter":
        wrong.append(f"{source}: the adapter is unnamed — the probe could not read the device")
    if not backend or backend == "none":
        wrong.append(f"{source}: the backend is unnamed")
    if "repeat" not in report:
        wrong.append(
            f"{source}: no \"repeat\" field — this report was not written by the committed probe"
        )
    if not report.get("compute"):
        wrong.append(f"{source}: nothing came back from the GPU")
    tiers = report.get("tiers", [])
    names = [tier.get("tier") for tier in tiers]
    if tuple(names) != TIERS:
        wrong.append(f"{source}: the tiers are {names}, not {list(TIERS)}")
    for tier in tiers:
        name = tier.get("tier")
        if not tier.get("answered"):
            wrong.append(f"{source}: tier {name} never answered")
        elif not tier.get("agrees"):
            wrong.append(
                f"{source}: tier {name} DISAGREES — gpu {tier.get('gpu')} cpu {tier.get('cpu')}"
            )
        if tier.get("gpu") != tier.get("cpu"):
            wrong.append(f"{source}: tier {name} gpu {tier.get('gpu')} != cpu {tier.get('cpu')}")
        if not tier.get("elements_per_second"):
            wrong.append(f"{source}: tier {name} has no throughput — nothing was measured")
    if expect_adapter is not None and expect_adapter.lower() not in adapter.lower():
        wrong.append(f"{source}: adapter is {adapter!r}, expected something matching {expect_adapter!r}")
    return wrong


def hash_of(index: int) -> int:
    """The shader's hash, restated — the same arithmetic the probe runs twice."""
    h = (index * 2_654_435_761) & 0xFFFFFFFF
    h ^= index >> 13
    h = (h * 2_246_822_519) & 0xFFFFFFFF
    h ^= h >> 15
    return h


def count_on_cpu_here(first: int, count: int) -> int:
    """How many of `first..first+count` the hash catches, computed here."""
    return sum(1 for index in range(first, first + count) if hash_of(index) % 7 == 0)


def expected_counts(elements: int) -> dict[str, int]:
    """The CPU's answers for `elements`, computed here a third time.

    The probe has the shader and the Rust `count_on_cpu`; this is a Python
    restatement of the same hash, so a report whose `cpu` fields were edited
    to match a wrong `gpu` is caught by a third arithmetic.
    """
    count = count_on_cpu_here
    return {
        "whole": count(0, elements),
        "halves": count(0, elements // 2) + count(elements // 2, elements - elements // 2),
        "quarter": count(0, elements // 4),
    }


def check_counts(report: dict, elements: int, source: str) -> list[str]:
    """That the report's `cpu` totals are what the hash says, not what it claims."""
    expected = expected_counts(elements)
    wrong: list[str] = []
    for tier in report.get("tiers", []):
        name = tier.get("tier")
        if name in expected and tier.get("cpu") != expected[name]:
            wrong.append(
                f"{source}: tier {name} cpu is {tier.get('cpu')}, the hash says {expected[name]}"
            )
    return wrong


def check_csv(path: Path, report: dict) -> list[str]:
    """The per-frame CSV beside a report: every measured frame agrees.

    The aggregate `agrees` in the JSON is the *last* readback's word. The CSV
    is every frame's, and a tier whose frames disagreed half the time and
    happened to end on an agreeing one would pass the JSON alone.
    """
    wrong: list[str] = []
    try:
        with path.open(encoding="utf-8", newline="") as handle:
            rows = list(csv.DictReader(handle))
    except (OSError, csv.Error) as error:
        return [f"{path.name}: {error}"]
    if not rows:
        return [f"{path.name}: no rows"]
    expected_columns = {"adapter", "tier", "pass", "frame", "gpu", "cpu", "seconds", "passes"}
    if set(rows[0].keys()) != expected_columns:
        return [f"{path.name}: columns are {sorted(rows[0].keys())}"]
    if rows[0]["adapter"] != report.get("adapter"):
        wrong.append(
            f"{path.name}: adapter {rows[0]['adapter']!r} != the report's {report.get('adapter')!r}"
        )
    # Grouped by (tier, pass): `halves` runs two passes over two different
    # ranges, and their answers differ on purpose — grouping by tier alone
    # would read that as disagreement.
    seen_per_tier: dict[str, int] = {}
    per_pass: dict[tuple[str, str], set[str]] = {}
    for row in rows:
        seen_per_tier[row["tier"]] = seen_per_tier.get(row["tier"], 0) + 1
        per_pass.setdefault((row["tier"], row["pass"]), set()).add(row["gpu"])
        if row["gpu"] == "":
            wrong.append(f"{path.name}: tier {row['tier']} frame {row['frame']} has no readback")
        elif row["gpu"] != row["cpu"]:
            wrong.append(
                f"{path.name}: tier {row['tier']} frame {row['frame']} gpu {row['gpu']} != cpu {row['cpu']}"
            )
        try:
            seconds = float(row["seconds"])
        except ValueError:
            wrong.append(
                f"{path.name}: tier {row['tier']} frame {row['frame']} seconds is {row['seconds']!r}"
            )
            continue
        if seconds <= 0.0:
            wrong.append(f"{path.name}: tier {row['tier']} frame {row['frame']} took {seconds} s")
    for (tier_name, pass_index), answers in per_pass.items():
        if len(answers) != 1:
            wrong.append(
                f"{path.name}: tier {tier_name} pass {pass_index} answered differently across "
                f"frames: {sorted(answers)}"
            )
    # The `pass` values are 0..n-1 for the tier's passes — a column every row
    # of which reads `99` is a column that says nothing, so its values are
    # checked against the report's pass list.
    expected_passes = {
        (tier.get("tier"), str(index))
        for tier in report.get("tiers", [])
        for index in range(len(tier.get("passes", [])))
    }
    # The renamed `passes` column is the tier's pass count — a number the
    # report states, so the CSV must say the same thing rather than anything
    # at all.
    for row in rows:
        tier_name = row["tier"]
        tier_shaped = next(
            (t for t in report.get("tiers", []) if t.get("tier") == tier_name),
            None,
        )
        stated = (
            len(tier_shaped.get("passes", []))
            if isinstance(tier_shaped.get("passes"), list)
            else tier_shaped.get("passes")
            if tier_shaped is not None
            else None
        )
        if stated is not None and row["passes"] != str(stated):
            wrong.append(
                f"{path.name}: tier {tier_name} row says passes {row['passes']}, "
                f"the report says {stated}"
            )
    for (tier_name, pass_index), answers in per_pass.items():
        if (tier_name, pass_index) not in expected_passes:
            wrong.append(
                f"{path.name}: tier {tier_name} pass {pass_index} is not one of the tier's passes"
            )
    # The JSON's `cpu` fields are checked against a third arithmetic elsewhere;
    # the CSV's are only checked against their own `gpu`, so a file whose `gpu`
    # and `cpu` were both edited to the same wrong number would sail through.
    # Each pass's `first`/`count` and its `cpu` are cross-checked against the
    # hash here too, so an internally consistent lie is still a lie.
    for tier in report.get("tiers", []):
        for pass_index, ask in enumerate(tier.get("passes", [])):
            first, count = ask.get("first"), ask.get("count")
            if first is None or count is None:
                continue
            expected = count_on_cpu_here(first, count)
            seen = {
                row["cpu"]
                for row in rows
                if row["tier"] == tier.get("tier") and row["pass"] == str(pass_index)
            }
            if seen and seen != {str(expected)}:
                wrong.append(
                    f"{path.name}: tier {tier.get('tier')} pass {pass_index} covers "
                    f"{first}..{first + count}, the hash says {expected}, the CSV says {sorted(seen)}"
                )
    # The CSV's seconds must add up to the JSON's `seconds` for the tier: an
    # edited CSV whose frames were all multiplied keeps its internal ratios and
    # would otherwise pass.
    per_tier_seconds: dict[str, float] = {}
    for row in rows:
        try:
            per_tier_seconds[row["tier"]] = per_tier_seconds.get(row["tier"], 0.0) + float(row["seconds"])
        except ValueError:
            pass
    for tier in report.get("tiers", []):
        name = tier.get("tier")
        if tier.get("seconds") and name in per_tier_seconds:
            stated, summed = tier["seconds"], per_tier_seconds[name]
            if stated > 0 and not (0.9 * stated <= summed <= 1.1 * stated):
                wrong.append(
                    f"{path.name}: tier {name} frames sum to {summed:.3f} s, the report says {stated:.3f} s"
                )
    for tier in report.get("tiers", []):
        name = tier.get("tier")
        passes = len(tier.get("passes", []))
        want = tier.get("measured") or 0
        got = seen_per_tier.get(name, 0)
        # `measured` counts dispatches; a tier with two passes of N frames is 2N
        # rows, which is what `measured` sums to across its passes.
        if got != want:
            wrong.append(
                f"{path.name}: tier {name} has {got} frames in the CSV, the report measured {want}"
            )
        if passes and got % passes:
            wrong.append(
                f"{path.name}: tier {name} has {got} frames over {passes} passes, not a whole number each"
            )
    return wrong


def still_difference(local: Path, remote: Path) -> int | None:
    """The largest channel difference between two stills, 0..255; `None` if
    they cannot be compared (Pillow absent, sizes differ)."""
    try:
        from PIL import Image, ImageChops
    except ImportError:
        return None
    a = Image.open(local).convert("RGB")
    b = Image.open(remote).convert("RGB")
    if a.size != b.size:
        return None
    diff = ImageChops.difference(a, b)
    # Pillow 11 names it `get_flattened_data`; older versions `getdata`. The
    # film lane reads pixels the same way, for the same reason.
    data = diff.get_flattened_data() if hasattr(diff, "get_flattened_data") else diff.getdata()
    return max(max(pixel) for pixel in data)


def self_tier_ratios(directory: Path, pairs: list[tuple[str, int]]) -> list[str]:
    """Ada ÷ llvmpipe for every tier of every size, from the JSONs."""
    out: list[str] = []
    for label, elements in pairs:
        for tier in TIERS:
            ada = llv = None
            for adapter, into in (("default", "ada"), ("llvmpipe", "llv")):
                path = directory / f"node3-{adapter}-{elements}.json"
                if not path.is_file():
                    continue
                found = next(
                    (t.get("elements_per_second") for t in read(path).get("tiers", [])
                     if t.get("tier") == tier),
                    None,
                )
                if found:
                    if into == "ada":
                        ada = found
                    else:
                        llv = found
            if ada and llv:
                out.append(f"| {label} | {tier} | **{ada / llv:.2f}×** |")
    return out


def means_and_medians(directory: Path, pairs: list[tuple[str, int]]) -> str:
    """One sentence per size: the whole tier's mean frame time and its median.

    The two statistics do not have to match — the mean is dragged up by the
    slow frames — but both must come from the artefacts, which is the whole
    point of generating them.
    """
    out: list[str] = []
    for label, elements in pairs:
        parts: list[str] = []
        for adapter in ("default", "llvmpipe"):
            stem = directory / f"node3-{adapter}-{elements}"
            if not stem.with_suffix(".csv").is_file():
                continue
            with stem.with_suffix(".csv").open(encoding="utf-8", newline="") as handle:
                times = [
                    float(row["seconds"]) * 1000
                    for row in csv.DictReader(handle)
                    if row["tier"] == "whole" and row["pass"] == "0"
                ]
            if times:
                name = "Ada" if adapter == "default" else "llvmpipe"
                parts.append(f"{name} 均值 {sum(times) / len(times):.2f} ms / 中位 {statistics.median(times):.2f} ms")
        if parts:
            out.append(f"- {label}：{'；'.join(parts)}。")
    return "\n".join(out)


def repeat_rows(directory: Path, pairs: list[tuple[str, int]]) -> list[str]:
    """The floor/marginal table, generated from the repeat CSVs.

    The experiment ran at 1M and 10M elements — its own sizes, not the
    throughput table's (100k and 10M) — so the sizes are repeated here rather
    than inherited from the caller.
    
    For each device and size: T(K=1) and T(K=8) are the medians of the whole
    tier's frames; the floor is (8·T₁ − T₈)/7 and one dispatch is (T₈ − T₁)/7,
    which is just solving frame time = floor + K × dispatch for both K. A
    dispatch is "resolvable" when the difference between the two medians
    exceeds three times the wider inter-quartile range — otherwise the run
    cannot tell work from noise, and says so instead of quoting a rate it
    cannot support.
    """
    lines: list[str] = []
    rates: list[str] = []
    repeat_pairs = [("1M", 1_000_000), ("10M", 10_000_000)]
    for label, elements in repeat_pairs:
        for adapter in ("default", "llvmpipe"):
            times: dict[int, list[float]] = {}
            ok = True
            for repeat in (1, 8):
                path = directory / "repeat" / f"{adapter}-{elements}-{repeat}.csv"
                if not path.is_file():
                    ok = False
                    break
                with path.open(encoding="utf-8", newline="") as handle:
                    times[repeat] = sorted(
                        float(row["seconds"]) * 1000
                        for row in csv.DictReader(handle)
                        if row["tier"] == "whole" and row["pass"] == "0"
                    )
            if not ok or len(times.get(1, [])) < 4 or len(times.get(8, [])) < 4:
                continue
            t1, t8 = statistics.median(times[1]), statistics.median(times[8])
            iqr1 = times[1][len(times[1]) * 3 // 4] - times[1][len(times[1]) // 4]
            iqr8 = times[8][len(times[8]) * 3 // 4] - times[8][len(times[8]) // 4]
            floor = (8 * t1 - t8) / 7
            dispatch = (t8 - t1) / 7
            spread = max(iqr1, iqr8, 0.5)
            if dispatch > 0 and (t8 - t1) > 3 * spread:
                verdict = f"可分辨：边际 {elements / (dispatch / 1000) / 1e6:.0f} M el/s"
            else:
                verdict = "低于噪声（上界见正文）"
            name = "5880 Ada" if adapter == "default" else "llvmpipe（同机）"
            lines.append(
                f"| {name} | {label} | {t1:.2f} ms | {t8:.2f} ms | {floor:.2f} ms | "
                f"{dispatch:.2f} ms | {verdict} |"
            )
            if dispatch > 0 and (t8 - t1) > 3 * spread:
                rates.append(f"{name} {label} {elements / (dispatch / 1000) / 1e6:.0f} M el/s")
    if rates:
        lines.append("")
        lines.append(f"边际吞吐（只含可分辨的尺寸）：{'，'.join(rates)}。")
    return lines


def tables(directory: Path) -> str:
    """The report's two tables, computed from the artefacts.

    Hand-copying numbers into prose is how this report drifted: the probe was
    re-run with more frames, the JSONs were regenerated, and the tables still
    quoted the earlier run — up to 18% wrong, self-consistent, and impossible
    to spot without dividing the table by the files. So the tables are
    generated here and `check_report_tables` insists the document contains
    exactly this text.

    Two tables: throughput (what a frame of this pipeline gets through) and
    per-frame (`whole` tier: how long a frame takes on each device).
    """
    lines: list[str] = []
    pairs = [("100k", 100_000), ("10M", 10_000_000)]
    rows: list[tuple[str, str, int, float]] = []
    for label, elements in pairs:
        for adapter in ("default", "llvmpipe"):
            path = directory / f"node3-{adapter}-{elements}.json"
            if not path.is_file():
                continue
            report = read(path)
            whole = next((t for t in report.get("tiers", []) if t.get("tier") == "whole"), None)
            if whole is None or not whole.get("elements_per_second"):
                continue
            rows.append((label, adapter, elements, whole["elements_per_second"]))
    ratios = []
    if rows:
        lines.append("| 元素 | 设备 | 元素/秒（帧管线） | 每帧 |")
        lines.append("|---|---|---|---|")
        for label, adapter, elements, rate in rows:
            name = "5880 Ada" if adapter == "default" else "llvmpipe（同机）"
            lines.append(f"| {label} | {name} | {rate:,.0f} | {1000 * elements / rate:.2f} ms |")
        # The ratio per size, and per tier: the headline is `whole`, but the
        # halves and the quarter have their own ratios and each of them is a
        # number a reader will check.
        for label, elements in pairs:
            gpu = next((r for l, a, e, r in rows if l == label and a == "default"), None)
            cpu = next((r for l, a, e, r in rows if l == label and a == "llvmpipe"), None)
            if gpu and cpu:
                ratios.append(f"{label} **{gpu / cpu:.2f}×**")
        if ratios:
            lines.append("")
            lines.append(f"帧管线吞吐比（Ada ÷ 同机 llvmpipe）：{'，'.join(ratios)}。")
        tier_ratios = self_tier_ratios(directory, pairs)
        if tier_ratios:
            lines.append("")
            lines.append("各档比值：")
            lines.append("")
            lines.append("| 元素 | 档位 | Ada ÷ llvmpipe |")
            lines.append("|---|---|---|")
            lines += tier_ratios
    lines.append("")
    lines.append(means_and_medians(directory, pairs))

    repeat = repeat_rows(directory, pairs)
    if repeat:
        lines.append("")
        lines.append("| 设备 | 元素 | T(K=1) | T(K=8) | 解出地板 | 一次 dispatch | 结论 |")
        lines.append("|---|---|---|---|---|---|---|")
        lines += repeat

    lines.append("")
    lines.append("| 设备 | 元素 | 帧数 | 最小 | 中位 | 最大 |")
    lines.append("|---|---|---|---|---|---|")
    for label, elements in pairs:
        for adapter in ("default", "llvmpipe"):
            stem = directory / f"node3-{adapter}-{elements}"
            if not stem.with_suffix(".csv").is_file():
                continue
            with stem.with_suffix(".csv").open(encoding="utf-8", newline="") as handle:
                rows_csv = [
                    row for row in csv.DictReader(handle)
                    if row["tier"] == "whole" and row["pass"] == "0"
                ]
            times = sorted(float(row["seconds"]) * 1000 for row in rows_csv)
            if not times:
                continue
            name = "5880 Ada" if adapter == "default" else "llvmpipe（同机）"
            lines.append(
                f"| {name} | {label} | {len(times)} | {times[0]:.2f} ms | "
                f"{statistics.median(times):.2f} ms | {times[-1]:.2f} ms |"
            )
    return "\n".join(lines)


def check_report_tables(directory: Path, report_path: Path) -> list[str]:
    """The report's tables are the artefacts', not a memory of them."""
    if not report_path.is_file():
        return [f"{report_path.name} is missing"]
    report = report_path.read_text(encoding="utf-8")
    generated = tables(directory)
    if not generated:
        return ["the tables could not be generated: no reports in the directory"]
    missing = [line for line in generated.splitlines() if line.strip() and line not in report]
    if missing:
        return [
            f"GPU-COMPUTE.md does not contain {len(missing)} line(s) of the table generated from "
            f"the artefacts, e.g. {missing[0]!r} — the tables must be pasted from `--tables`"
        ]
    # Presence alone is not enough: a *stale copy* of a table satisfies a
    # presence-only check while the generated version sits somewhere else, and
    # a reader at the stale copy reads superseded numbers (measured — the
    # per-frame table survived as a duplicate exactly this way). Each table's
    # header must appear exactly once.
    # The four tables' header rows, named explicitly: a keyword guess would
    # silently let a future table escape the exactly-once check.
    headers = [
        "| 元素 | 设备 | 元素/秒（帧管线） | 每帧 |",
        "| 元素 | 档位 | Ada ÷ llvmpipe |",
        "| 设备 | 元素 | 帧数 | 最小 | 中位 | 最大 |",
        "| 设备 | 元素 | T(K=1) | T(K=8) | 解出地板 | 一次 dispatch | 结论 |",
    ]
    # A header that is not in the generated output means that table had no
    # data to generate from (a size missing, say) — nothing to pin.
    for header in [h for h in headers if h in generated]:
        count = report.count(header + "\n")
        if count != 1:
            return [
                f"GPU-COMPUTE.md has {count} copies of the table {header!r} — exactly one is "
                "allowed, so a reader cannot land on a stale duplicate"
            ]
    return []


def check_repeat(directory: Path) -> list[str]:
    """The floor/marginal experiment's invariant: the answer does not depend on `--repeat`.

    `--repeat 8` dispatches the same ask eight times per frame into a buffer
    cleared before each pass. The *count* must be the same number as at
    `--repeat 1` — if the clearing were missing it would be eight times the
    count, and the experiment's timing would be measuring a different question.
    This is the invariant that keeps the timing table honest, so it is checked
    from the files rather than asserted in prose.
    """
    repeat_dir = directory / "repeat"
    if not repeat_dir.is_dir():
        return [f"{repeat_dir} is missing: the floor/marginal experiment is not recorded "
                "(set MIDORI_REPORTS to the report tree)"]
    wrong: list[str] = []
    for adapter in ("default", "llvmpipe"):
        for elements in (1_000_000, 10_000_000):
            counts: dict[int, dict[str, str]] = {}
            for repeat in (1, 8):
                path = repeat_dir / f"{adapter}-{elements}-{repeat}.csv"
                if not path.is_file():
                    wrong.append(f"{path.name} is missing")
                    continue
                try:
                    with path.open(encoding="utf-8", newline="") as handle:
                        rows = list(csv.DictReader(handle))
                except (OSError, csv.Error) as error:
                    wrong.append(f"{path.name}: {error}")
                    continue
                per_pass: dict[str, set[str]] = {}
                for row in rows:
                    per_pass.setdefault(f"{row['tier']}/{row['pass']}", set()).add(row["gpu"])
                for key, seen in per_pass.items():
                    if len(seen) != 1:
                        wrong.append(f"{path.name}: {key} answered differently across frames: {sorted(seen)}")
                counts[repeat] = {key: next(iter(seen)) for key, seen in per_pass.items() if len(seen) == 1}
            if len(counts) == 2 and counts[1] != counts[8]:
                wrong.append(
                    f"{adapter} {elements}: repeat 1 says {counts[1]}, repeat 8 says {counts[8]} — "
                    "the tally is not cleared before each pass, so the eight repeats are summing"
                )
            # The timing invariant: eight repeats are eight times the work, so
            # the frames cannot take the same time as one. A K=8 file whose
            # frames match a K=1 file's is a copy of it, not a measurement.
            times: dict[int, list[float]] = {}
            for repeat, path_ in ((1, f"{adapter}-{elements}-1.csv"), (8, f"{adapter}-{elements}-8.csv")):
                p_ = directory / "repeat" / path_
                if p_.is_file():
                    with p_.open(encoding="utf-8", newline="") as handle:
                        times[repeat] = [
                            float(row["seconds"]) * 1000
                            for row in csv.DictReader(handle)
                            if row["tier"] == "whole" and row["pass"] == "0"
                        ]
            if len(times.get(1, [])) > 2 and len(times.get(8, [])) > 2:
                # A copy is detectable exactly: re-timing eight times the work
                # on the same device cannot reproduce the first run's frame
                # times to the digit. A *median* close to the K=1 one, though,
                # is legitimate — on the Ada a 1M-element dispatch is so cheap
                # that K=8's median sits within noise of K=1's, and that is the
                # finding, not a forgery.
                if [f"{t:.6f}" for t in times[8]] == [f"{t:.6f}" for t in times[1]]:
                    wrong.append(
                        f"{adapter} {elements}: the repeat-8 file's frame times are identical, "
                        "to six decimals, to the repeat-1 file's — it is a copy of that run, "
                        "not eight times the work"
                    )
    return wrong


def check_stills(directory: Path) -> list[str]:
    """The stills of one scene at one instant, on the two devices.

    The same binary renders `scenes/particles/dense.toml` at `--at 2.0` here
    (llvmpipe) and on node-3 (the Ada). Local runs are byte-identical (the
    second local still pins that); across the two rasterisers the pixels differ
    by at most one step of one channel — sub-pixel blend rounding, not a
    different scene. The lane measures that itself rather than trusting the
    sentence: a still that diverged would be red here.
    """
    if not directory.is_dir():
        return [f"{directory} is missing (set MIDORI_REPORTS to the report tree)"]
    local = directory / "dense-node1.png"
    again = directory / "dense-node1-again.png"
    remote = directory / "dense-node3.png"
    for path in (local, again, remote):
        if not path.is_file():
            return [f"{path.name} is missing"]
    wrong: list[str] = []
    if hashlib.sha256(local.read_bytes()).digest() != hashlib.sha256(again.read_bytes()).digest():
        wrong.append("the two local stills are not byte-identical — llvmpipe is not deterministic here")
    largest = still_difference(local, remote)
    if largest is None:
        wrong.append("the stills could not be compared (no Pillow, or different sizes)")
    elif largest > 1:
        wrong.append(
            f"the two devices' stills differ by up to {largest}/255 in a channel — "
            "more than rasteriser rounding"
        )
    return wrong


def check_gpu_reports(directory: Path) -> list[str]:
    """The node-3 reports: real GPU, same answers, every frame agreeing."""
    if not directory.is_dir():
        return [f"{directory} is missing: the GPU reports are not here "
                "(set MIDORI_REPORTS to the report tree)"]
    wrong: list[str] = []
    seen_gpu = False
    for path in sorted(directory.glob("node3-*.json")):
        report = read(path)
        # The file name carries the element count: node3-<adapter>-<n>.json
        stem = path.stem
        elements = int(stem.rsplit("-", 1)[1]) if stem.rsplit("-", 1)[1].isdigit() else 100_000
        adapter = report.get("adapter", "").lower()
        if "llvmpipe" not in adapter:
            seen_gpu = True
            wrong += check_report(report, expect_adapter=None, source=path.name)
        else:
            wrong += check_report(report, expect_adapter="llvmpipe", source=path.name)
        wrong += check_counts(report, elements, path.name)
        csv_path = path.with_suffix(".csv")
        if not csv_path.is_file():
            wrong.append(f"{csv_path.name} is missing: the per-frame record of {path.name}")
        else:
            wrong += check_csv(csv_path, report)
    if not seen_gpu:
        wrong.append(f"{directory}: no report from a hardware GPU — only llvmpipe")
    # This machine's own shipped report is checked too: it is regenerated by
    # the lane, so a stale one (written by a binary before the `repeat` field,
    # say) is something to be told about rather than left in place.
    local = directory / "node1-llvmpipe.json"
    if local.is_file():
        local_report = read(local)
        if "repeat" not in local_report:
            wrong.append(f"node1-llvmpipe.json: no \"repeat\" field — regenerate it with the committed probe")
        wrong += check_counts(local_report, 100_000, "node1-llvmpipe.json")
    return wrong


def selftest() -> int:
    """The lane's own logic, with a negative for every check."""
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # The fixture is this machine's real 100k report, so the third arithmetic
    # agrees with it by construction and the negatives below are the only red.
    counts = {"whole": 14152, "halves": 14152, "quarter": 3553}
    good = {
        "adapter": "llvmpipe (LLVM 15.0.6, 256 bits)",
        "backend": "Vulkan",
        "repeat": 1,
        "compute": True,
        "tiers": [
            {
                "tier": t, "answered": True, "agrees": True,
                "gpu": counts[t], "cpu": counts[t], "elements_per_second": 10.0,
                "measured": 1, "passes": [{}],
            }
            for t in TIERS
        ],
    }
    expect(check_report(good, expect_adapter="llvmpipe", source="t") == [], "a clean report passes")
    expect(check_report(good, expect_adapter="nvidia", source="t"), "the adapter must match what is asked")
    silent = json.loads(json.dumps(good))
    silent["tiers"][1]["answered"] = False
    silent["tiers"][1]["agrees"] = False
    silent["tiers"][1]["gpu"] = None
    expect(any("never answered" in w for w in check_report(silent, expect_adapter=None, source="t")), "a silent tier is red")
    disagree = json.loads(json.dumps(good))
    disagree["tiers"][2]["gpu"] = 2
    disagree["tiers"][2]["agrees"] = False
    found = check_report(disagree, expect_adapter=None, source="t")
    expect(any("DISAGREES" in w for w in found) and any("!= cpu" in w for w in found), "a disagreeing tier is red twice")
    unnamed = json.loads(json.dumps(good))
    unnamed["adapter"] = "no adapter"
    expect(any("unnamed" in w for w in check_report(unnamed, expect_adapter=None, source="t")), "an unnamed adapter is red")
    unmeasured = json.loads(json.dumps(good))
    unmeasured["tiers"][0]["elements_per_second"] = None
    expect(any("no throughput" in w for w in check_report(unmeasured, expect_adapter=None, source="t")), "an unmeasured tier is red")
    short = json.loads(json.dumps(good))
    short["tiers"] = short["tiers"][:2]
    expect(any("not ['whole', 'halves', 'quarter']" in w for w in check_report(short, expect_adapter=None, source="t")), "a missing tier is red")
    # The third arithmetic: the probe's published numbers for 100k and 10M.
    expect(expected_counts(100_000) == {"whole": 14152, "halves": 14152, "quarter": 3553}, "100k counts match the probe's")
    expect(expected_counts(10_000_000)["whole"] == 1_430_264, "10M whole matches the probe's")
    expect(expected_counts(10_000_000)["quarter"] == 358_291, "10M quarter matches the probe's")
    expect(check_counts(good, 100_000, "t") == [], "the published cpu values pass the third arithmetic")
    edited = json.loads(json.dumps(good))
    edited["tiers"][0]["cpu"] = 14153
    expect(any("the hash says" in w for w in check_counts(edited, 100_000, "t")), "an edited cpu value is red")
    # The GPU reports on disk: a hardware one must be among them.
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        expect(any("missing" in w for w in check_gpu_reports(tmp / "nope")), "a missing directory is red")
        (tmp / "node3-default-100000.json").write_text(json.dumps(good), encoding="utf-8")
        expect(any("no report from a hardware GPU" in w for w in check_gpu_reports(tmp)), "only-llvmpipe is red")
        hardware = json.loads(json.dumps(good))
        hardware["adapter"] = "NVIDIA RTX 5880 Ada Generation"
        (tmp / "node3-default-100000.json").write_text(json.dumps(hardware), encoding="utf-8")
        # A hardware report now needs its per-frame CSV beside it.
        found = check_gpu_reports(tmp)
        expect(any("is missing: the per-frame record" in w for w in found), "a report without its CSV is red")
        # `good` measures one frame per tier with one pass each, so the CSV is
        # one row per tier.
        csv_text = (
            "adapter,tier,pass,frame,gpu,cpu,seconds,passes\n"
            "\"NVIDIA RTX 5880 Ada Generation\",whole,0,0,14152,14152,0.010000,1\n"
            "\"NVIDIA RTX 5880 Ada Generation\",halves,0,0,14152,14152,0.010000,1\n"
            "\"NVIDIA RTX 5880 Ada Generation\",quarter,0,0,3553,3553,0.010000,1\n"
        )
        (tmp / "node3-default-100000.csv").write_text(csv_text, encoding="utf-8")
        expect(check_gpu_reports(tmp) == [], "a hardware report with its CSV passes")

    # The CSV check, on its own: every frame must agree, and count what the report counted.
    def one_tier_report(measured: int) -> dict:
        return {
            "adapter": "llvmpipe (LLVM 15.0.6, 256 bits)",
            "backend": "Vulkan",
            "repeat": 1,
            "compute": True,
            "tiers": [{"tier": "whole", "measured": measured, "passes": [{}]}],
        }

    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        body = (
            "adapter,tier,pass,frame,gpu,cpu,seconds,passes\n"
            "\"llvmpipe (LLVM 15.0.6, 256 bits)\",whole,0,0,10,10,0.010000,1\n"
            "\"llvmpipe (LLVM 15.0.6, 256 bits)\",whole,0,1,10,10,0.010000,1\n"
        )
        (tmp / "a.csv").write_text(body, encoding="utf-8")
        expect(check_csv(tmp / "a.csv", one_tier_report(2)) == [], "every frame agreeing passes")
        found = check_csv(tmp / "a.csv", one_tier_report(3))
        expect(any("frames in the CSV, the report measured 3" in w for w in found), "a frame count that disagrees is red")
        bad_frame = body.replace("whole,0,1,10,10,", "whole,0,1,10,11,")
        (tmp / "a.csv").write_text(bad_frame, encoding="utf-8")
        found = check_csv(tmp / "a.csv", one_tier_report(2))
        expect(any("frame 1 gpu 10 != cpu 11" in w for w in found), "a frame that disagrees is red — the JSON's last-word `agrees` would not have seen it")
        silent_frame = body.replace("whole,0,1,10,10,", "whole,0,1,,10,")
        (tmp / "a.csv").write_text(silent_frame, encoding="utf-8")
        found = check_csv(tmp / "a.csv", one_tier_report(2))
        expect(any("frame 1 has no readback" in w for w in found), "a frame with no readback is red")
        (tmp / "a.csv").write_text(body.replace("0.010000,1\n\"llvmpipe (LLVM 15.0.6, 256 bits)\",whole,0,1", "0.000000,1\n\"llvmpipe (LLVM 15.0.6, 256 bits)\",whole,0,1"), encoding="utf-8")
        found = check_csv(tmp / "a.csv", one_tier_report(2))
        expect(any("took 0.0 s" in w for w in found), "a frame that took no time is red")
        renamed = body.replace("llvmpipe (LLVM 15.0.6, 256 bits)", "some other device")
        (tmp / "a.csv").write_text(renamed, encoding="utf-8")
        found = check_csv(tmp / "a.csv", one_tier_report(2))
        expect(any("adapter" in w and "!=" in w for w in found), "a CSV from another device than its report is red")

    # An internally consistent lie: `gpu` and `cpu` both edited to the same wrong
    # number keeps their agreement, so only a third arithmetic can tell.
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        ask = {"first": 0, "count": 16}
        truth = count_on_cpu_here(0, 16)
        shaped = {
            "adapter": "llvmpipe (LLVM 15.0.6, 256 bits)",
            "backend": "Vulkan",
            "repeat": 1,
            "compute": True,
            "tiers": [{
                "tier": "whole", "measured": 1, "seconds": 0.01,
                "passes": [ask],
            }],
        }
        line = f'"llvmpipe (LLVM 15.0.6, 256 bits)",whole,0,0,{{v}},{{v}},0.010000,1\n'
        (tmp / "b.csv").write_text("adapter,tier,pass,frame,gpu,cpu,seconds,passes\n" + line.format(v=truth), encoding="utf-8")
        expect(check_csv(tmp / "b.csv", shaped) == [], f"the hash's own answer ({truth}) passes")
        (tmp / "b.csv").write_text("adapter,tier,pass,frame,gpu,cpu,seconds,passes\n" + line.format(v=truth + 1), encoding="utf-8")
        found = check_csv(tmp / "b.csv", shaped)
        expect(
            any("the hash says" in w for w in found),
            f"gpu and cpu both edited to the same wrong number is caught by the hash: {found}",
        )
        # Seconds that were all multiplied keep their ratios: only the JSON says.
        scaled = line.format(v=truth).replace("0.010000", "0.100000")
        (tmp / "b.csv").write_text("adapter,tier,pass,frame,gpu,cpu,seconds,passes\n" + scaled, encoding="utf-8")
        found = check_csv(tmp / "b.csv", shaped)
        expect(any("the report says" in w for w in found), "frame seconds that do not add up to the report's are caught")

    # The stills: byte-identical locally, within one step across devices.
    try:
        from PIL import Image
    except ImportError:
        Image = None
    if Image is not None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            base = Image.new("RGB", (4, 4), (10, 20, 30))
            base.save(tmp / "dense-node1.png")
            base.save(tmp / "dense-node1-again.png")
            base.save(tmp / "dense-node3.png")
            expect(check_stills(tmp) == [], "identical stills pass")
            # One step off in one channel: rasteriser rounding, still fine.
            Image.new("RGB", (4, 4), (10, 20, 31)).save(tmp / "dense-node3.png")
            expect(check_stills(tmp) == [], "a one-step difference across devices passes")
            # Two steps: more than rounding.
            Image.new("RGB", (4, 4), (10, 20, 32)).save(tmp / "dense-node3.png")
            found = check_stills(tmp)
            expect(any("differ by up to 2/255" in w for w in found), "a two-step difference is red")
            # Local runs disagreeing: the software rasteriser is not deterministic.
            Image.new("RGB", (4, 4), (10, 20, 31)).save(tmp / "dense-node1-again.png")
            found = check_stills(tmp)
            expect(any("not byte-identical" in w for w in found), "two local stills that differ are red")

    # The tables: generated from artefacts, and the report must contain them
    # line for line. A hand-copied table was once 18% wrong and self-consistent;
    # this is what stops that happening again.
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        shaped = {
            "adapter": "llvmpipe (LLVM 15.0.6, 256 bits)",
            "backend": "Vulkan",
            "repeat": 20,
            "compute": True,
            "tiers": [{
                "tier": "whole", "answered": True, "agrees": True,
                "gpu": 100, "cpu": 100, "elements": 100_000,
                "measured": 20, "seconds": 1.0, "elements_per_second": 2_000_000.0,
                "passes": [{}],
            }],
        }
        (tmp / "node3-default-100000.json").write_text(json.dumps(shaped), encoding="utf-8")
        (tmp / "node3-default-100000.csv").write_text(
            "adapter,tier,pass,frame,gpu,cpu,seconds,passes\n"
            "llvmpipe (LLVM 15.0.6, 256 bits),whole,0,0,100,100,0.050000,1\n",
            encoding="utf-8",
        )
        generated = tables(tmp)
        expect("2,000,000" in generated and "50.00 ms" in generated, "the table is generated from the artefact")
        report = Path(tmp / "GPU-COMPUTE.md")
        report.write_text("# t\n\n" + generated + "\n", encoding="utf-8")
        expect(check_report_tables(tmp, report) == [], "a report carrying the generated table passes")
        report.write_text("# t\n\n" + generated.replace("2,000,000", "99,999") + "\n", encoding="utf-8")
        found = check_report_tables(tmp, report)
        expect(
            any("must be pasted from" in w for w in found),
            "a hand-edited table is red, naming a line"
        )
        # A stale duplicate: the report carries the generated table twice. A
        # presence-only check passes that; exactly-once is the guard.
        report.write_text("# t\n\n" + generated + "\n\n" + generated + "\n", encoding="utf-8")
        found = check_report_tables(tmp, report)
        expect(
            any("exactly one is allowed" in w for w in found),
            "a duplicated table is red — presence-only would have passed it",
        )
        report.write_text("# t\n\n" + generated + "\n", encoding="utf-8")
        expect(check_report_tables(tmp, report) == [], "restored: single copy passes")

    print(f"compute selftest: {checks} assertions passed")
    return EXIT_OK


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--elements", type=int, default=100_000)
    parser.add_argument("--frames", type=int, default=20)
    parser.add_argument("--timeout", type=int, default=180)
    parser.add_argument("--tables", action="store_true", help="print the report's tables")
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--skip-gpu-reports", action="store_true", help="only the local run")
    parser.add_argument("--out", type=Path, default=None, help="where the local report goes")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if args.tables:
        if not REPORT_DIR.is_dir():
            print(f"compute: the report tree {REPORT_DIR} is not here — set MIDORI_REPORTS to the reports root",
                  file=sys.stderr)
            return EXIT_PREREQ
        print(tables(REPORT_DIR))
        return EXIT_OK
    if not binary().is_file():
        print(f"compute: {binary()} is not built", file=sys.stderr)
        return EXIT_PREREQ
    out = args.out or Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target") / "compute" / "local.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    try:
        report = run_probe(out, args.elements, args.frames, args.timeout, out.with_suffix(".csv"))
        wrong = check_report(report, expect_adapter="llvmpipe", source="local")
        wrong += check_counts(report, args.elements, "local")
        if not args.skip_gpu_reports:
            wrong += check_gpu_reports(REPORT_DIR)
            wrong += check_stills(REPORT_DIR)
            wrong += check_repeat(REPORT_DIR)
            wrong += check_report_tables(REPORT_DIR, REPORT_DIR.parent / "GPU-COMPUTE.md")
    except Failed as error:
        print(f"compute: {error}", file=sys.stderr)
        return EXIT_FAILED
    for line in wrong:
        print(f"✗ {line}", file=sys.stderr)
    if wrong:
        print(f"✗ {sys.argv[0]}", file=sys.stderr)
        return EXIT_FAILED
    rate = report["tiers"][0].get("elements_per_second") or 0.0
    print(
        f"✓ {report['adapter']} on {report['backend']}: 3 of 3 tiers agree at {args.elements} elements "
        f"({rate:.0f} el/s here, software); GPU reports in {REPORT_DIR.name}/ checked"
    )
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
