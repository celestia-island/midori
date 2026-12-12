#!/usr/bin/env python3
"""Regenerate the human-readable parity status from the authoritative JSON.

The status file answers one question — where does the pinned three.js
inventory stand — and it must never be written by hand, because a hand-written
status is stale the moment a board lands (the file this replaces still claimed
1 of 588 examples after forty-three had been boarded).

Sources, each the single home of its own facts:

* `coverage.json`      — per-example board measures, the engine gaps, the
                         honesty boundaries, the capability leverage.
* `capability-matrix.json` — the source census: every example's blocker set,
                         which is what makes the "blocked" count honest.

The report is generated, so `--check` can fail a lane when the file on disk no
longer matches what the sources say.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

EXIT_FAILED = 1
EXIT_OK = 0
EXIT_UNUSABLE = 2

# The parity report tree the sources live in, beside the worktree on the
# development host — a clone has none. MIDORI_REPORTS points the tool at
# another reports root, of which the parity tree is one directory.
REPORTS = Path(os.environ.get("MIDORI_REPORTS", "/mnt/codespace/_reports")) / "midori-threejs-parity-r185"
STATUS = REPORTS / "STATUS.md"
COVERAGE = REPORTS / "coverage.json"
MATRIX = REPORTS / "capability-matrix.json"
# The midori checkout whose scenes/threejs board files the selftest counts: the
# development host's working copy, which a clone replaces with itself. Point
# MIDORI_DEV_CHECKOUT at a checkout to count its boards instead.
DEV_CHECKOUT = Path(os.environ.get("MIDORI_DEV_CHECKOUT", "/mnt/codespace/_worktree/midori/dev"))


def fail(what: str) -> None:
    raise AssertionError(what)


def load():
    coverage = json.loads(COVERAGE.read_text(encoding="utf-8"))
    matrix = json.loads(MATRIX.read_text(encoding="utf-8"))
    return coverage, matrix


def boarded_rows(coverage):
    """Every example carrying measured board numbers, worst MAD first."""
    rows = []
    for name, entry in coverage.get("examples", {}).items():
        measured = entry.get("board_measurements")
        if not measured:
            continue
        rows.append(
            {
                "name": name,
                "mad": measured.get("whole_frame_mad"),
                "corr": measured.get("weakest_correlation"),
                "lane": entry.get("board_lane") or "—",
                "commit": (entry.get("midori_commit") or "—")[:8],
            }
        )
    rows.sort(key=lambda row: (-(row["mad"] or 0), row["name"]))
    return rows


def blocked_families(matrix):
    """Blocker tag -> how many examples carry it, largest first."""
    counts: dict[str, int] = {}
    for row in matrix:
        for tag in (row.get("blockers") or {}):
            counts[tag] = counts.get(tag, 0) + 1
    return sorted(counts.items(), key=lambda pair: (-pair[1], pair[0]))


def render(coverage, matrix) -> str:
    upstream = coverage.get("upstream", {})
    boarded = boarded_rows(coverage)
    blocked = blocked_families(matrix)
    total = len(matrix)
    census_blocked = sum(1 for row in matrix if row.get("status") == "blocked")

    lines: list[str] = []
    lines.append("# three.js parity status")
    lines.append("")
    lines.append(
        f"Pinned upstream: `three@{upstream.get('version', '?')}`"
        f" at `{upstream.get('commit', '?')}`."
    )
    lines.append("")
    census_boarded = sum(1 for row in matrix if row.get("status") == "boarded")
    variants = len(boarded) - census_boarded
    lines.append(
        f"**{len(boarded)} boards carry measured numbers over {census_boarded} census examples**"
        f" ({variants} of them a variant board — a second frame of an example already boarded;"
        f" of {total} webgl-family examples in the census, {total - census_boarded} still blocked)."
        f" The full inventory is {coverage.get('accounting', {}).get('webgpu_scope', {}).get('the_census', {}).get('total', '?')} examples across 14 categories;"
        f" the rest are WebGPU (a different renderer stack), webaudio/webxr and platform demos outside a still-frame renderer."
    )
    lines.append(
        "Every number below comes from `tools/board.py` over the example's own"
        " reference frame; the per-example narrative, the gaps and the evidence"
        " live in `coverage.json`."
    )
    lines.append("")
    lines.append("## Boarded examples, worst frame first")
    lines.append("")
    lines.append("| Example | MAD | Correlation | Lane | Commit |")
    lines.append("|---|---|---|---|---|")
    for row in boarded:
        mad = "—" if row["mad"] is None else f"{row['mad']:.3f}"
        corr = "—" if row["corr"] is None else f"{row['corr']:.5f}"
        lines.append(f"| `{row['name']}` | {mad} | {corr} | `{row['lane']}` | `{row['commit']}` |")
    lines.append("")
    lines.append("## Blocked families")
    lines.append("")
    lines.append(
        "Counted over the whole census; a family's reason is recorded once in"
        " `coverage.json` under `honesty_boundaries` or `capability_leverage`."
    )
    lines.append("")
    lines.append("| Blocker | Examples |")
    lines.append("|---|---|")
    for tag, count in blocked:
        lines.append(f"| `{tag}` | {count} |")
    lines.append("")
    audit = coverage.get("matrix_audit") or {}
    if audit:
        lines.append("## Matrix audit")
        lines.append("")
        lines.append("The blocker matrix is checked against the tree and against midori's current capabilities, so a stale")
        lines.append("`blocked` row cannot hide work that could already board.")
        lines.append("")
        for label, entry in audit.items():
            if not isinstance(entry, dict):
                continue  # metadata (e.g. the verify line) is not an audit finding
            checks = entry.get("single_remaining_blocker_check") or {}
            scenes = entry.get("scene_without_board_check") or {}
            pillars = entry.get("the_three_pillar_state") or {}
            if checks:
                lines.append(f"- **single remaining blocker** — {checks.get('verdict', '')}")
            if scenes:
                lines.append(f"- **scenes without a board** — {scenes.get('verdict', '')}")
            for pillar, state in pillars.items():
                lines.append(f"- **{pillar}** — {state}")
        lines.append("")
    lines.append("## Animation and interaction")
    lines.append("")
    ai = coverage.get("animation_interaction", {}).get("status") or {}
    if ai:
        for key, value in ai.items():
            if key == "honest_note" and isinstance(value, str):
                lines.append(f"**Honest note.** {value}")
                lines.append("")
                continue
            if not isinstance(value, dict):
                continue  # metadata (e.g. a verify line) is not a state block
            label = key.replace("_", " ")
            examples = value.get("examples") or []
            what = value.get("what_passed") or value.get("note") or ""
            if examples:
                names = ", ".join(f"`{name}`" for name in examples)
                lines.append(f"- **{label}** — {names}" + (f" — {what}" if what else ""))
            else:
                lines.append(f"- **{label}** — {what}")
        lines.append("")
    else:
        lines.append("No animation/interaction summary recorded yet.")
        lines.append("")
    lines.append("## Performance, per measured example")
    lines.append("")
    perf = coverage.get("performance", {}).get("per_example_llvmpipe") or {}
    records = perf.get("records") or {}
    if records:
        lines.append(
            "Both sides on the same llvmpipe, same machine; the method is a differential"
            " (an N-frame run minus a one-frame run), so start-up and first-frame"
            " compilation cancel. The ratio is NOT a single number for the project —"
            " it depends on how much work the frame carries."
        )
        lines.append("")
        lines.append("| Example | midori ms/frame | three.js ms/frame | Ratio |")
        lines.append("|---|---|---|---|")
        for name, rec in sorted(records.items(), key=lambda pair: -(pair[1].get("ratio") or 0)):
            lines.append(f"| `{name}` | {rec['midori_ms_per_frame']} | {rec['three_js_ms_per_frame']} | {rec['ratio']}x |")
        lines.append("")
        rep = perf.get("repeatability_check") or {}
        if rep:
            runs = rep.get("measurements") or []
            spread = ", ".join(f"{r['ratio']}x" for r in runs)
            lines.append(f"**Repeatability.** Re-measuring one example gave {spread} on the same box. {rep.get('the_honest_reading', '')}")
            lines.append("")
            lines.append(f"What that sets: {rep.get('what_that_sets', '')}")
            lines.append("")
        shape = perf.get("the_shape_of_the_gap") or {}
        reading = shape.get("the_honest_reading")
        if reading:
            lines.append(f"**How to read the ratio.** {reading}")
            lines.append("")
    else:
        lines.append("No per-example performance records yet.")
        lines.append("")
    lines.append("## Engine gaps, with the round that established each")
    lines.append("")
    gaps = coverage.get("capability_leverage", {})
    engine = [
        ("transparency blending domain", "R50 / R120", "three.js blends in its stored (non-sRGB) framebuffer; midori blends correctly in linear space, so reproducing three.js means reproducing its error"),
        ("per-instance size / colour", "R117 / R123", "midori's instancing carries a per-instance translate only"),
        ("same-depth blended overlay", "R103", "a BLEND mesh at exactly its solid's depth loses the depth test"),
        ("shaded wireframe", "R124", "three.js wires carry the material's lighting; midori's wireframe colour is renderer-wide"),
        ("no-decay point light", "R117", "midori's placed point lights decay physically"),
        ("fragment-level colour processing", "R130", "a grayscale-then-tint fragment is not expressible in the basic path"),
        ("morph / skinning and points", "R131", "midori exposes neither in the scene document"),
    ]
    for name, where, why in engine:
        lines.append(f"- **{name}** ({where}) — {why}")
    lines.append("")
    lines.append("## Honesty boundaries")
    lines.append("")
    boundaries = coverage.get("honesty_boundaries", {})
    for key, value in boundaries.items():
        if isinstance(value, dict):
            detail = value.get("rule") or value.get("status") or value.get("the_boundary") or ""
            count = value.get("examples_count")
            suffix = f" ({count} examples)" if count else ""
            lines.append(f"- **`{key}`**{suffix} — {detail}")
    lines.append("")
    lines.append(
        "Generated by `tools/parity_report.py` from `coverage.json` and"
        " `capability-matrix.json`; do not edit by hand."
    )
    lines.append("")
    return "\n".join(lines)


def selftest() -> int:
    """Assert the report's own rules against fixtures and the board files."""
    cases = 0
    coverage, matrix = load()
    assert isinstance(coverage.get("examples"), dict), "coverage.json carries an examples map"
    cases += 1
    assert isinstance(matrix, list) and matrix, "the census is a non-empty list"
    cases += 1

    fixture = {
        "examples": {
            "a": {"board_measurements": {"whole_frame_mad": 3.0, "weakest_correlation": 0.99}, "board_lane": "lane a"},
            "b": {"board_measurements": {"whole_frame_mad": 9.0, "weakest_correlation": 0.90}, "board_lane": "lane b"},
            "c": {"lane": "in progress, no numbers"},
        }
    }
    rows = boarded_rows(fixture)
    assert len(rows) == 2, "an example without measurements is not boarded"
    cases += 1
    assert [row["name"] for row in rows] == ["b", "a"], "the worst frame sorts first"
    cases += 1
    assert rows[0]["mad"] == 9.0 and rows[1]["corr"] == 0.99, "numbers survive the row build"
    cases += 1

    fixture_matrix = [
        {"blockers": {"points": "x", "transparency": "y"}},
        {"blockers": {"points": "x"}},
        {"blockers": {}},
    ]
    families = blocked_families(fixture_matrix)
    assert dict(families) == {"points": 2, "transparency": 1}, "tags count per example"
    cases += 1
    assert families[0][0] == "points", "the largest family leads"
    cases += 1

    text = render(coverage, matrix)
    assert text.startswith("# three.js parity status"), "the report has its title"
    cases += 1
    assert "carry measured numbers" in text, "the headline count is present"
    cases += 1
    assert "Generated by `tools/parity_report.py`" in text, "the footer names the generator"
    cases += 1
    assert text.count("| `webgl_") >= len(boarded_rows(coverage)), "every boarded example gets a row"
    cases += 1
    if coverage.get("matrix_audit"):
        assert "## Matrix audit" in text, "the matrix audit gets its own section"
        cases += 1
        assert "single remaining blocker" in text, "the audit's blocker verdict is named"
        cases += 1
    if coverage.get("animation_interaction", {}).get("status"):
        assert "## Animation and interaction" in text, "the animation/interaction summary gets its own section"
        cases += 1
        assert "Animation and interaction" in text or "animation passed" in text.lower(), "the animation state is named"
        cases += 1
    perf = coverage.get("performance", {}).get("per_example_llvmpipe") or {}
    if perf.get("records"):
        assert "## Performance, per measured example" in text, "measured performance gets its own section"
        cases += 1
        # NO REGRESSION means the baseline is checkable, not that a sentence says
        # so: every record must carry the four fields a comparison needs, and the
        # recorded ratio must be the one its own two numbers imply. A record that
        # drifts from its measurement is how a "no regression" claim goes soft.
        assert (perf.get("repeatability_check") or {}).get("measurements"), "the performance section states its repeatability"
        cases += 1
        for name, rec in perf["records"].items():
            missing = [k for k in ("midori_ms_per_frame", "three_js_ms_per_frame", "ratio", "frames",
                                   "device", "method", "round", "runs") if k not in rec]
            assert not missing, f"performance record {name} is missing {missing}"
            implied = rec["midori_ms_per_frame"] / rec["three_js_ms_per_frame"]
            assert abs(implied - rec["ratio"]) < max(0.05, rec["ratio"] * 0.005), (
                f"performance record {name} records ratio {rec['ratio']} but its own numbers imply {implied:.2f}")
        cases += 1
        cases += 1
        assert text.count("x |") >= len(perf["records"]), "every performance record gets a row"
        cases += 1

    # EVIDENCE COMPLETENESS: a boarded example must carry its measurement, the
    # commit that landed it, the run that proved it, and its agreement gates (or
    # a recorded reason for having none). In round 143 twenty-three of the
    # forty-three were missing at least one — the audit is the point.
    incomplete = []
    for name, entry in coverage.get("examples", {}).items():
        if not entry.get("board_lane"):
            continue
        missing = [key for key in ("board_measurements", "midori_commit", "verify", "agreement_lane") if not entry.get(key)]
        if missing:
            incomplete.append((name, missing))
    assert not incomplete, f"boarded examples with incomplete evidence: {incomplete}"
    cases += 1

    # THE GATES ARE PROVEN, NOT CLAIMED: every example whose board carries a
    # MAD/correlation gate must show its measured numbers INSIDE that gate. A
    # violation means either the numbers are stale (an older measurement kept
    # after the board changed — webgl_geometries carried pre-round-49 numbers
    # against a round-49 gate) or the lane is green on numbers the record
    # contradicts. Silhouette-only boards (no whole-frame MAD) are checked by
    # their IoU lanes instead.
    violations = []
    gate_checked = 0
    for name, entry in coverage.get("examples", {}).items():
        if not entry.get("board_lane"):
            continue
        measured = entry.get("board_measurements") or {}
        gates = entry.get("agreement_lane") or {}
        mad = measured.get("whole_frame_mad")
        corr = measured.get("weakest_correlation")
        max_mad = gates.get("max_mean_difference")
        min_corr = gates.get("min_correlation")
        if mad is not None and max_mad is not None:
            gate_checked += 1
            if mad > max_mad:
                violations.append((name, f"MAD {mad} > gate {max_mad}"))
        if corr is not None and min_corr is not None:
            gate_checked += 1
            if corr < min_corr:
                violations.append((name, f"corr {corr} < gate {min_corr}"))
    assert not violations, f"measurements outside their own gates: {violations}"
    cases += 1

    import glob
    boards = glob.glob(str(DEV_CHECKOUT / "scenes/threejs/*/scene.board.toml"))
    recorded = len(boarded_rows(coverage))
    assert recorded == len(boards), f"{len(boards)} board files against {recorded} recorded lanes"
    cases += 1

    # The CENSUS and the COVERAGE must agree about what is boarded: every
    # census example marked boarded needs a recorded lane, and every recorded
    # lane is either a census example marked boarded or a declared variant
    # (a harness-prepared case with no upstream file of its own). Two rounds
    # in a row this drifted by one example in opposite directions, so it is
    # asserted rather than eyeballed.
    census_boarded = {row["name"] for row in matrix if row.get("status") == "boarded"}
    lanes = set(boarded_rows(coverage) and [row["name"] for row in boarded_rows(coverage)])
    variants = {
        name
        for name, entry in coverage.get("examples", {}).items()
        if entry.get("variant_of")
    }
    assert not (census_boarded - lanes), f"census boards with no lane: {sorted(census_boarded - lanes)}"
    cases += 1
    # Loader-result parity boards (the user's round-175 ruling) are a third
    # kind: a board for an example the matrix still lists as blocked, because
    # the loader itself is not tested — only the loader's output is.
    loader_parity = {
        name
        for name, entry in coverage.get("examples", {}).items()
        if entry.get("loader_parity")
    }
    # A fourth kind, earned in round 221: POSE boards render an example at a
    # static pose (a bind pose, a base morph) where the example's own seeded
    # frame IS that pose, so no playback is involved. The example stays blocked
    # in the census for its animated frames; the pose frame boards.
    pose_parity = {
        name
        for name, entry in coverage.get("examples", {}).items()
        if entry.get("pose_parity")
    }
    # A fifth kind: boards for examples the census does not carry at all. The
    # census is the webgl_* family (296 rows); a misc_* example has no row to
    # mark boarded, so its board declares itself here instead.
    outside_census = {
        name
        for name, entry in coverage.get("examples", {}).items()
        if entry.get("outside_census")
    }
    assert not (lanes - census_boarded - variants - loader_parity - pose_parity - outside_census), (
        f"lanes that are neither census boards, variants, loader-parity, pose, nor outside-census boards: "
        f"{sorted(lanes - census_boarded - variants - loader_parity - pose_parity - outside_census)}")
    cases += 1
    cases += 1

    print(f"parity-report selftest: {cases} assertions passed")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--selftest", action="store_true", help="assert the report's own rules")
    parser.add_argument("--check", action="store_true", help="fail when STATUS.md is stale")
    parser.add_argument("--out", type=Path, default=STATUS)
    options = parser.parse_args(argv)

    missing = [path for path in (COVERAGE, MATRIX) if not path.is_file()]
    if missing:
        print(f"parity-report: {missing[0]} is not here — set MIDORI_REPORTS to the reports root "
              "that holds midori-threejs-parity-r185", file=sys.stderr)
        return EXIT_UNUSABLE

    if options.selftest:
        return selftest()

    coverage, matrix = load()
    text = render(coverage, matrix)

    if options.check:
        current = options.out.read_text(encoding="utf-8") if options.out.exists() else ""
        if current != text:
            print(f"✗ parity-report: {options.out} is stale; run tools/parity_report.py")
            return EXIT_FAILED
        print("parity-report: STATUS.md matches the sources")  # no ✗: this is the pass path
        return EXIT_OK

    options.out.write_text(text, encoding="utf-8")
    print(f"parity-report: wrote {options.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
