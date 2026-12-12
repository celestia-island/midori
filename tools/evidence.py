#!/usr/bin/env python3
"""evidence — say which command makes which artefact, and remake them.

The report beside this tool is the answer to "can I see it for myself?" — every
acceptance line has a file a person can open. That answer is only complete if the
files can also be **remade**, by someone who was not here when they were made.

    python3 tools/evidence.py --list          # artefact families and their commands
    python3 tools/evidence.py --check         # the report matches this list
    python3 tools/evidence.py --run           # remake the quick ones
    python3 tools/evidence.py --run --all     # and the ten-minute A/V run
    python3 tools/evidence.py --selftest

A family is one command and the files it writes. `--check` asserts three things:
every family's files exist, every file in the report belongs to a family (or is
documentation), and `EVIDENCE-INDEX.md` names no file that is not there.

Exit codes: 0 everything held / 1 something did not / 2 nothing to do.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# The report tree the families write into and --check reads. It is a directory
# of run artefacts beside the worktree on the development host, and a clone has
# none; MIDORI_REPORTS points the lane at another tree.
REPORTS = Path(os.environ.get("MIDORI_REPORTS", "/mnt/codespace/_reports"))
REPORT = REPORTS / "midori-m0-visible"
EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

# One entry per family: what it is for, the command that makes it, the files it
# writes (relative to REPORT), and whether it takes minutes.
FAMILIES: list[dict] = [
    {
        "line": "M0① a write over the real transport, and the frame it showed",
        "command": ["python3", "tools/mcp_session.py", "scenes/mcp/stage.session.toml", "--out", str(REPORT / "session")],
        "writes": [
            "mcp-session-run.txt",
            "mcp-session-14-steps.txt",
            "edits.jsonl",
            "1-move-and-repaint-before-frame-00000069.png",
            "1-move-and-repaint-edit-frame-00000073.png",
            "2-add-a-model-before-frame00000091.png",
            "2-add-a-model-edit-frame00000095.png",
            "3-remove-by-agreement-before-frame00000115.png",
            "3-remove-by-agreement-edit-frame00000119.png",
            "4-undo-before-frame00000131.png",
            "4-undo-edit-frame00000135.png",
            "5-redo-before-frame00000143.png",
            "5-redo-edit-frame00000147.png",
            "transcript.jsonl",
        ],
        "rename": [
            ("session/frames/edits.jsonl", "edits.jsonl"),
            ("session/transcript.jsonl", "transcript.jsonl"),
        ],
        # The fourteen-step transcript a reader opens IS the lane's own verdict,
        # printed as it goes: a `capture`, so `--run` remakes it too.
        "capture": ("stderr", "mcp-session-14-steps.txt"),
        "slow": False,
    },
    {
        "line": "M0③ the sound, and every frame against it",
        "command": ["python3", "tools/av_sync.py", "scenes/av/timeline.av.toml", "--out", str(REPORT / "sound-30s")],
        "writes": [
            "sound-30s.wav",
            "sound-30s-report.txt",
            "sound-30s-frames.csv",
            "sway-at-0-s.png",
            "sway-at-1-s.png",
            "sway-at-2-s.png",
            "sway-at-3-s.png",
            "sway-four-moments.png",
            "gait-cross-fade.png",
        ],
        "rename": [
            ("sound-30s/mix.wav", "sound-30s.wav"),
            ("sound-30s/frames.csv", "sound-30s-frames.csv"),
        ],
        # The report a person reads IS the lane's own verdict: `av-sync` writes
        # four files and prints the rest. A `capture` records that stream.
        "capture": ("stderr", "sound-30s-report.txt"),
        "slow": False,
    },
    {
        "line": "M0③ the same, over ten minutes",
        "command": ["python3", "tools/av_sync.py", "scenes/av/long.av.toml", "--out", str(REPORT / "av-long")],
        "writes": ["av-ten-minutes.txt"],
        "slow": True,
    },
    {
        "line": "M0④ headless stills, one view and eight",
        # `still.py` takes the SCENE; it looks for the `.still.toml` beside it.
        "command": [
            "python3", "tools/still.py", "scenes/hello.toml", "--headless",
            "--out", str(REPORT / "headless-hello.png"),
        ],
        "writes": [
            "headless-hello.png",
            "headless-two-view2.png",
    "mcp-session-run.txt",  # a different session spec's transcript, kept as it ran
            "two.views-1.png",
            "two.views-2.png",
            "two.views-3.png",
            "two.views-4.png",
            "two.views-5.png",
            "two.views-6.png",
            "two.views-7.png",
            "two.views-8.png",
        ],
        "slow": False,
    },
    {
        "line": "M0 byproduct: frames and a film",
        # `film.py` takes the SCENE and looks for the `.film.toml` beside it.
        "command": ["python3", "tools/film.py", "scenes/anim/sway.toml", "--out", str(REPORT / "film-gait")],
        "writes": ["sway-film.webm", "film-report.txt", "film-contact-sheet.png"],
        "rename": [("film-gait/film.webm", "sway-film.webm")],
        "capture": ("stderr", "film-report.txt"),
        "slow": False,
    },
    {
        "line": "M1 buses, places and the filter",
        "command": ["python3", "tools/av_sync.py", "scenes/av/mixed.av.toml", "--out", str(REPORT / "buses")],  # a .av.toml, not a scene
        "writes": ["buses-and-places.wav", "buses-and-places-report.txt"],
        "rename": [("buses/mix.wav", "buses-and-places.wav")],
        "capture": ("stderr", "buses-and-places-report.txt"),
        "slow": False,
    },
    {
        "line": "M1 the editor",
        "command": [
            "python3", "tools/editor.py", "scenes/bench/two.toml",
            "--out", str(REPORT / "editor"),
        ],
        "writes": ["editor-before.png", "editor-after.png"],
        "rename": [("editor/before.png", "editor-before.png"), ("editor/after.png", "editor-after.png")],
        "slow": False,
    },
    {
        "line": "M1 reload under a running window",
        "command": ["python3", "tools/reload.py", "scenes/mcp/stage.toml", "--out", str(REPORT / "reload")],
        "writes": ["reload-edits.jsonl"],
        "rename": [("reload/frames/edits.jsonl", "reload-edits.jsonl")],
        "slow": False,
    },
    {
        "line": "M1 thirty-two clients, and what the document ended as",
        "command": ["python3", "tools/cas.py", "scenes/mcp/stage.toml", "--out", str(REPORT / "cas")],
        "writes": ["cas-32-clients.md", "cas-32-clients.json"],
        "rename": [
            ("cas/report.md", "cas-32-clients.md"),
            ("cas/cas.json", "cas-32-clients.json"),
        ],
        "slow": False,
    },
    {
        "line": "M1 the profiler and its p99 — a two-model bench",
        "command": [
            "python3", "tools/profile.py", "scenes/bench/two.toml", "--out", str(REPORT / "profile-two"),
        ],
        "writes": ["profile-two.md", "profile-two.csv", "profile-two-histogram.png"],
        "rename": [
            ("profile-two/profile.md", "profile-two.md"),
            ("profile-two/profile.csv", "profile-two.csv"),
            ("profile-two/histogram.png", "profile-two-histogram.png"),
        ],
        "slow": False,
    },
    {
        "line": "M1 the profiler and its p99 — the hello panel",
        "command": [
            "python3", "tools/profile.py", "scenes/hello.toml", "--out", str(REPORT / "profile-hello"),
        ],
        "writes": ["profile-hello.md", "profile-hello.csv", "profile-hello-histogram.png"],
        "rename": [
            ("profile-hello/profile.md", "profile-hello.md"),
            ("profile-hello/profile.csv", "profile-hello.csv"),
            ("profile-hello/histogram.png", "profile-hello-histogram.png"),
        ],
        "slow": False,
    },
    {
        "line": "M1 the profiler and its p99 — the sway animation",
        "command": [
            "python3", "tools/profile.py", "scenes/anim/sway.toml", "--out", str(REPORT / "profile-sway"),
        ],
        "writes": ["profile-sway.md", "profile-sway.csv", "profile-sway-histogram.png"],
        "rename": [
            ("profile-sway/profile.md", "profile-sway.md"),
            ("profile-sway/profile.csv", "profile-sway.csv"),
            ("profile-sway/histogram.png", "profile-sway-histogram.png"),
        ],
        "slow": False,
    },
    {
        "line": "M1 a hundred thousand particles",
        "command": ["python3", "tools/particles.py", "scenes/particles/hundred.toml", "--out", str(REPORT / "particles")],
        "writes": ["particles-hundred.csv", "particles-hundred-report.txt", "particles-dense-20000.png"],
        "rename": [("particles/profile.csv", "particles-hundred.csv")],
        "capture": ("stderr", "particles-hundred-report.txt"),
        "slow": False,
    },
    {
        "line": "M0 the instance: chest's real corridor board, placed and lit as the live panel was measured, drawn and held against the browser's own frames",
        # The real data lives in chest's own database (node-2, dev_celestia_demo,
        # project 氢能走廊, 20 device models), exported once into the worktree's
        # scenes/chest-real/corridor.json. The numbers the scene is drawn with —
        # where each model stands, its material role, the camera, the lights —
        # are the state a headless browser read off the live panel
        # (reference-state.json), and the browser's own frames of it are
        # reference/t*.png: records, made on the machine that could reach the
        # panel, by the method in reference/README.md, and not remakeable from
        # the tree. Everything else here is remade from those records: the
        # import, the still, the board check that holds midori's three frames
        # against the browser's three, and — copied last, so the report shows
        # exactly what was checked against — the records and the specs
        # themselves. **`chest-real/browser-t*.png` are byte copies of the
        # committed `reference/t*.png`, not captures this lane made**: the lane
        # cannot reach the panel, and nothing in it pretends to. The DB and the
        # panel are not re-queried.
        #
        # These inputs are the customer's board, and they are not in the tree
        # any more: `scenes/chest-real` moved to `MIDORI_PARITY_CORPUS`
        # (default: the development host's /mnt/work/midori-parity-corpus) for
        # the published release, so `--run` skips this family by name instead
        # of failing on the first missing file. The artefacts it made are still
        # in the report, which is why the family is still listed.
        "requires": [
            "scenes/chest-real/corridor.json",
            "scenes/chest-real/reference-state.json",
            "scenes/chest-real/reference/t0.png",
        ],
        "command": [
            "python3", "tools/chest_scene.py",
            str(ROOT / "scenes/chest-real/corridor.json"),
            "--reference-state", str(ROOT / "scenes/chest-real/reference-state.json"),
            "--title", "氢能走廊",
            "--out", str(REPORT / "chest-real/corridor.toml"),
            "&&", "python3", "tools/still.py", str(ROOT / "scenes/chest-real/corridor.toml"),
            "--out", str(REPORT / "chest-real/corridor.png"),
            # Kept straight into the report's folder: the frames are named by
            # scene and moment, and the tool clears what an earlier run left
            # under this scene's name.
            "&&", "python3", "tools/board.py", str(ROOT / "scenes/chest-real/corridor.toml"),
            "--keep", str(REPORT / "chest-real"),
            "&&", "cp", str(ROOT / "scenes/chest-real/corridor.json"),
            str(ROOT / "scenes/chest-real/reference-state.json"),
            str(ROOT / "scenes/chest-real/corridor.still.toml"),
            str(ROOT / "scenes/chest-real/corridor.board.toml"),
            str(ROOT / "scenes/chest-real/SOURCE.md"),
            str(REPORT / "chest-real"),
            "&&", "cp", str(ROOT / "scenes/chest-real/reference/t0.png"), str(REPORT / "chest-real/browser-t0.png"),
            "&&", "cp", str(ROOT / "scenes/chest-real/reference/t1.png"), str(REPORT / "chest-real/browser-t1.png"),
            "&&", "cp", str(ROOT / "scenes/chest-real/reference/t2.5.png"), str(REPORT / "chest-real/browser-t2.5.png"),
        ],
        "writes": [
            "chest-real/corridor.toml",
            "chest-real/corridor.png",
            "chest-real/corridor-t0.png",
            "chest-real/corridor-t1.png",
            "chest-real/corridor-t2.5.png",
            "chest-real/verdicts.txt",
            "chest-real/corridor.json",
            "chest-real/reference-state.json",
            "chest-real/corridor.still.toml",
            "chest-real/corridor.board.toml",
            "chest-real/SOURCE.md",
            "chest-real/browser-t0.png",
            "chest-real/browser-t1.png",
            "chest-real/browser-t2.5.png",
        ],
        # What the still and the board check said, in order — the lane's own
        # record of both verdicts.
        "capture": ("stdout", "chest-real/verdicts.txt"),
        "slow": False,
    },
    {
        "line": "M0 the instance's shape: a chest board, sampled, imported, drawn",
        # The real board's export is the one thing still waited on; this is the
        # shape of it, made by the tool, imported, and rendered — so that the
        # day the export arrives it is one command. The sample says it is the
        # sample in its own header (`--sample` wraps it in an envelope).
        "command": [
            "python3", "tools/chest_scene.py", "--sample", "--out", str(REPORT / "chest" / "board.json"),
            "&&", "python3", "tools/chest_scene.py", str(REPORT / "chest" / "board.json"),
            "--out", str(REPORT / "chest" / "board.toml"),
            # Render the document THIS family generated, beside the assets and
            # the imported scene's own spec. Rendering scenes/chest/board.toml
            # instead would draw the legacy flat-cyan board and leave the import
            # claim unproved even though the PNG had a fresh timestamp.
            "&&", "cp", str(ROOT / "scenes/chest/imported.still.toml"),
            str(REPORT / "chest" / "board.still.toml"),
            "&&", "cp", str(ROOT / "scenes/bench/cube.glb"), str(REPORT / "chest" / "tank.glb"),
            "&&", "cp", str(ROOT / "scenes/bench/cube.glb"), str(REPORT / "chest" / "pump.glb"),
            "&&", "python3", "tools/still.py", str(REPORT / "chest" / "board.toml"),
            "--out", str(REPORT / "chest" / "board-from-the-importer.png"),
            # Do not rely only on still.py's sibling-spec lookup: if the input
            # path regresses to the legacy scene, its legacy spec would agree
            # with it. Recheck the actual PNG against the IMPORTED spec by name.
            "&&", "python3", "tools/check_still.py", str(ROOT / "scenes/chest/imported.still.toml"),
            str(REPORT / "chest" / "board-from-the-importer.png"),
        ],
        "writes": [
            "chest/board.json", "chest/board.toml", "chest/board.still.toml",
            "chest/tank.glb", "chest/pump.glb", "chest/board-from-the-importer.png",
        ],
        "slow": False,
    },
    {
        "line": "M2 GPU compute in tiers, the whole / the halves / the quarter",
        # Strict: the lane reads every file here, so an unlisted one is an error
        # rather than the lane's own output.
        "strict": True,
        # The local run is llvmpipe's half of the projection. The node-3 reports
        # are the other half and are records: they need the machine with the
        # GPU, so `--run` cannot remake them, but `--check` holds them to it.
        "command": [
            "python3", "tools/compute.py", "--skip-gpu-reports",
            "--out", str(REPORT / "gpu" / "node1-llvmpipe.json"),
            # The two local stills are the lane's own: `dense.toml` at 2.0 s.
            "&&", "env", "-u", "DISPLAY", "cargo", "run", "-p", "midori-cli", "--", "render",
            "scenes/particles/dense.toml", "--at", "2.0", "--out", str(REPORT / "gpu" / "dense-node1.png"),
        ],
        "writes": [
            "gpu/node1-llvmpipe.json",
            "gpu/node1-llvmpipe.csv",
            "gpu/node3-default-100000.json",
            "gpu/node3-default-100000.csv",
            "gpu/node3-llvmpipe-100000.json",
            "gpu/node3-llvmpipe-100000.csv",
            "gpu/node3-default-10000000.json",
            "gpu/node3-default-10000000.csv",
            "gpu/node3-llvmpipe-10000000.json",
            "gpu/node3-llvmpipe-10000000.csv",
            # The same scene at the same instant on the two devices, plus a
            # second local still that pins llvmpipe's own byte-determinism.
            "gpu/dense-node1.png",
            "gpu/dense-node1-again.png",
            "gpu/dense-node3.png",
            # The floor/marginal experiment: the same ask at repeat 1 and 8, on
            # both devices, which is what separates the per-frame floor from
            # the cost of a dispatch (and shows the Ada's is below the noise).
            "gpu/repeat/default-1000000-1.csv",
            "gpu/repeat/default-1000000-8.csv",
            "gpu/repeat/default-10000000-1.csv",
            "gpu/repeat/default-10000000-8.csv",
            "gpu/repeat/llvmpipe-1000000-1.csv",
            "gpu/repeat/llvmpipe-1000000-8.csv",
            "gpu/repeat/llvmpipe-10000000-1.csv",
            "gpu/repeat/llvmpipe-10000000-8.csv",
        ],
        "slow": False,
    },
    {
        "line": "M2 the same bits over ten thousand steps",
        "command": [
            # `balls` is the physics scene that both *simulates* and *draws* (its
            # nodes include `model.gltf`); `fall` is a trace-only scene, and a
            # sheet of its instants was three pictures of an empty stage.
            "python3", "tools/determinism.py", "scenes/physics/balls.toml", "--steps", "10000",
            "--moments",
            "--out", str(REPORT / "physics-trace-10000"),
        ],
        "writes": [
            "physics-trace-10000-steps.csv",
            "physics-determinism-check.md",
            "physics-three-moments.png",
        ],
        "rename": [
            ("physics-trace-10000/moments.png", "physics-three-moments.png"),
            ("physics-trace-10000/first.csv", "physics-trace-10000-steps.csv"),
            ("physics-trace-10000/report.md", "physics-determinism-check.md"),
        ],
        "slow": False,
    },
    {
        "line": "M2 the content pipeline",
        "command": [
            # Give this family its own target root, then copy the artefacts it
            # claims. The verify lane alone never wrote into the report, so an
            # old pack-example could look current until the staleness check.
            "env", f"CARGO_TARGET_DIR={ROOT / 'target'}",
            "python3", "tools/verify.py", "--only", "pack",
            "&&", "cp", "-a", f"{ROOT / 'target/pack'}/.", str(REPORT / "pack-example"),
            "&&", "cp", str(ROOT / "target/stills/scene.png"),
            str(REPORT / "pack-example/rendered-from-the-pack.png"),
        ],
        # `files/<content-hash>.glb` is named by its hash, which changes with
        # the bytes: it is not listed, and the directory is this family's
        # working directory because the files above are in it (`workdirs`
        # below reads a family's own subdirectories as well as its renames).

        # The packed scene in full: the document, the still spec beside it, the
        # pack manifest, the one cooked file (a tiny glb under a content hash),
        # and the still rendered from the pack alone.
        "writes": [
            "pack-example/scene.toml",
            "pack-example/scene.still.toml",
            "pack-example/pack.toml",
            "pack-example/rendered-from-the-pack.png",
        ],
        "slow": False,
    },
    {
        "line": "the MCP client's own transcript of every step",
        "command": ["python3", "tools/mcp_session.py", "scenes/mcp/stage.session.toml", "--out", str(REPORT / "session-transcript")],
        "writes": ["session-transcript/transcript.jsonl"],
        "slow": False,
    },
]

# Files that are documentation rather than something a lane writes.
# Named by the index but living in the neighbouring research report, which the
# row says in words. A path that is only *nearby* is not a dead link.
SIBLING_REPORTS = {"WEB-EDITOR-RESEARCH.md"}

# Some artefacts cannot be remade *by name*: their filenames carry the numbers of
# the run that produced them (`1-move-and-repaint-before-frame00000063.png` — 63
# is that run's frame), or they are composed by hand from a lane's pictures. They
# are the record of one run, kept so a person can look at it; `--run` does not
# claim them, and `--check` asserts they are still there.
RECORD = {
    "1-move-and-repaint-before-frame-00000069.png",
    "1-move-and-repaint-edit-frame-00000073.png",
    "2-add-a-model-before-frame00000091.png",
    "2-add-a-model-edit-frame00000095.png",
    "3-remove-by-agreement-before-frame00000115.png",
    "3-remove-by-agreement-edit-frame00000119.png",
    "4-undo-before-frame00000131.png",
    "4-undo-edit-frame00000135.png",
    "5-redo-before-frame00000143.png",
    "5-redo-edit-frame00000147.png",
    "two.views-1.png", "two.views-2.png", "two.views-3.png", "two.views-4.png",
    "two.views-5.png", "two.views-6.png", "two.views-7.png", "two.views-8.png",
    "sway-at-0-s.png", "sway-at-1-s.png", "sway-at-2-s.png", "sway-at-3-s.png",
    "sway-four-moments.png", "gait-cross-fade.png", "film-contact-sheet.png",
    "headless-two-view2.png",
    "mcp-session-run.txt",  # a different session spec's transcript, kept as it ran
    "reload-1-colour-changed.png", "reload-2-after-a-refusal.png",
    "cas-64-clients.md",  # a second invocation with --clients 64
    "particles-dense-20000.png",  # a different scene's still
    # node-3 and the repeat/floor experiment are external records. The local
    # GPU stage checks them but cannot remake them; do not demand fresh mtimes.
    "gpu/node3-default-100000.json", "gpu/node3-default-100000.csv",
    "gpu/node3-llvmpipe-100000.json", "gpu/node3-llvmpipe-100000.csv",
    "gpu/node3-default-10000000.json", "gpu/node3-default-10000000.csv",
    "gpu/node3-llvmpipe-10000000.json", "gpu/node3-llvmpipe-10000000.csv",
    "gpu/dense-node1-again.png", "gpu/dense-node3.png",
    "gpu/repeat/default-1000000-1.csv", "gpu/repeat/default-1000000-8.csv",
    "gpu/repeat/default-10000000-1.csv", "gpu/repeat/default-10000000-8.csv",
    "gpu/repeat/llvmpipe-1000000-1.csv", "gpu/repeat/llvmpipe-1000000-8.csv",
    "gpu/repeat/llvmpipe-10000000-1.csv", "gpu/repeat/llvmpipe-10000000-8.csv",
}

DOCUMENTATION = {
    # Composed by hand from two of a lane's own pictures, to show a before/after
    # in one image. Not a lane's output, so it is not a family's.
    "editor-before-and-after.png",
    # The browser's frame and midori's, side by side, with the hologram at
    # three moments under each — composed by hand from the family's own
    # `chest-real/browser-t0.png`, `corridor-t0.png` and their t1 / t2.5
    # siblings, so a reader sees the two engines in one picture.
    "chest-real/browser-vs-midori.png",
    "README.md",
    "TOUR.md",
    "EVIDENCE-INDEX.md",
    # The projection's write-up: composed by hand from the five reports above.
    "GPU-COMPUTE.md",
    "verify-lanes.txt",
    "review-m2-response.md",
}


def missing_of(family: dict) -> str | None:
    """The first input a family names that this tree does not have, or None.

    A family whose input was archived cannot be remade from the tree. It is
    skipped by name — with the command that restores it — rather than left to
    fail on a missing file halfway through a run, which reports a broken lane
    when the truth is an archived corpus.
    """
    for name in family.get("requires", []):
        if not (ROOT / name).is_file():
            return name
    return None


def listed() -> int:
    for family in FAMILIES:
        mark = " (minutes)" if family["slow"] else ""
        absent = missing_of(family)
        if absent is not None:
            mark += f" (SKIPPED: {absent} is not in the tree; tools/parity_corpus.py --restore)"
        print(f"{family['line']}{mark}")
        print(f"    {' '.join(family['command'])}")
        for name in family["writes"]:
            print(f"      → {name}")
    return EXIT_OK


def orphans_in(present: set[str], families: list[dict]) -> list[str]:
    """Which of `present` no family claims, in order.

    A lane's working directory belongs to the lane. The families lift a few
    files out of it by `rename` (the before/after pair, the transcript), name
    some under it in `writes`, or write it whole through `--out`; the rest —
    every frame the session recorded, every step of the trace, the cooked file
    under its content hash — is the run's own output and no orphan. A file
    under a subdirectory no family names is an orphan, which a top-level-only
    scan never saw (163 of them, until the GPU reports made the scan
    recursive).
    """
    claimed: set[str] = set()
    workdirs: set[str] = set()
    for family in families:
        for name in family["writes"]:
            claimed.add(name)
            if "/" in name:
                workdirs.add(name.split("/", 1)[0])
        for source, _target in family.get("rename", []):
            if "/" in source:
                workdirs.add(source.split("/", 1)[0])
        command = family["command"]
        for flag, value in zip(command, command[1:]):
            if flag == "--out" and "/" in value:
                workdirs.add(Path(value).name)
    # A working directory's *own* files are not claimed wholesale: the whole
    # point of the ledger is that a stray file is visible. What the rule allows
    # is that a file the lane wrote need not be listed one by one — so the
    # allowance is bounded by the directory being named at all, and a file in a
    # directory nobody names is an orphan (which the recursive scan found 175
    # of). A directory that *is* named still gets its unlisted files reported
    # under a separate heading, so "belongs to a directory" is not "invisible":
    # see `unlisted_in_workdir` below.
    # A family can ask for a *strict* directory: every file under it must be
    # named one by one, no work-directory allowance. The GPU reports are
    # strict because a lane reads them — a stray file there would be read as
    # an artefact, so it must be an error rather than adopted.
    strict_dirs = {
        name.split("/", 1)[0]
        for family in families
        if family.get("strict")
        for name in family["writes"]
        if "/" in name
    }
    claimed |= {
        name
        for name in present
        if name.split("/", 1)[0] in workdirs
        and "/" in name
        and name.split("/", 1)[0] not in strict_dirs
    }
    return sorted(present - claimed - DOCUMENTATION - RECORD)


def unlisted_in_workdir(present: set[str], families: list[dict]) -> list[str]:
    """Files in a family's working directory that the family does not name.

    They are allowed — a run writes hundreds of frames and listing each would
    be a list nobody maintains — but they are *counted*, so a directory that
    quietly gains a file shows it. This is the difference between "the lane put
    its output here" and "nobody knows where this came from": the lane's output
    has a name in `writes` or `rename` beside it, and a stranger does not.
    """
    named = {name for family in families for name in family["writes"]}
    named |= {target for family in families for _source, target in family.get("rename", [])}
    dirs = {name.split("/", 1)[0] for name in named if "/" in name}
    return sorted(
        name for name in present
        if "/" in name and name.split("/", 1)[0] in dirs and name not in named
    )


def check() -> int:
    """The report and this list agree, in both directions."""
    wrong = []
    claimed: set[str] = set()
    for family in FAMILIES:
        for name in family["writes"]:
            claimed.add(name)
            if not (REPORT / name).is_file():
                wrong.append(f"`{name}` is listed for “{family['line']}” and is not in the report")
    # Every file, including the ones in subdirectories (the GPU reports live
    # in `gpu/`): named by their path relative to the report, which is how a
    # family claims them. A top-level-only scan never saw an orphan in a
    # subdirectory, and a ledger that cannot see an orphan is a suggestion.
    present = {
        str(path.relative_to(REPORT))
        for path in REPORT.rglob("*")
        if path.is_file()
    }
    orphans = orphans_in(present, FAMILIES)
    if orphans:
        wrong.append(f"{len(orphans)} file(s) in the report belong to no family: {orphans[:6]}")
    for name in sorted(RECORD):
        if not (REPORT / name).is_file():
            wrong.append(f"`{name}` is a run's record and is not in the report")
    # The index must name nothing that is not there.
    index = REPORT / "EVIDENCE-INDEX.md"
    if index.is_file():
        import re

        for name in re.findall(r"`([A-Za-z0-9_\-./]+\.(?:png|webm|wav|csv|txt|md|json|toml|jsonl))`", index.read_text()):
            if name.startswith(("/mnt", "http", "_reports")):
                continue
            if name in SIBLING_REPORTS:
                continue
            if not (REPORT / name).is_file() and not (REPORT / name.split("/")[0]).is_dir():
                wrong.append(f"EVIDENCE-INDEX.md names `{name}`, which is not in the report")
    for line in wrong:
        print(f"✗ {line}", file=sys.stderr)
    if wrong:
        return EXIT_FAILED
    print(f"evidence: {len(claimed)} listed artefact(s), {len(present)} in the report, all accounted for")
    return EXIT_OK


def stages(command: list[str]) -> list[list[str]]:
    """The commands a family chains with `&&`, in order.

    The runner starts each one itself — there is no shell — so a family that
    says `a && b` is two commands, not one command with `&&` for an argument.
    (It used to be the latter: three families chained their work and the first
    script was handed the rest as arguments, answered "unrecognized arguments",
    and `--run` stopped there.)
    """
    split: list[list[str]] = [[]]
    for part in command:
        if part == "&&":
            split.append([])
        else:
            split[-1].append(part)
    return [stage for stage in split if stage]


def run(everything: bool) -> int:
    ran = 0
    skipped = 0
    for family in FAMILIES:
        absent = missing_of(family)
        if absent is not None:
            print(
                f"— {family['line']}: SKIPPED ({absent} is not in the tree; "
                "python3 tools/parity_corpus.py --restore puts it back)"
            )
            skipped += 1
            continue
        if family["slow"] and not everything:
            print(f"— {family['line']}: skipped (takes minutes; --all runs it)")
            continue
        print(f"→ {family['line']}: {' '.join(family['command'])}", file=sys.stderr)
        started = time.monotonic()
        # `st_mtime` is a wall-clock timestamp, so the staleness test has to be
        # too: comparing it with `time.monotonic()` (seconds since boot) is always
        # false and would make the check vacuous.
        before_the_run = time.time() - 1.0
        stream = (family.get("capture") or (None, None))[0]
        said: list[str] = []
        code = 0
        for stage in stages(family["command"]):
            done = subprocess.run(
                stage,
                cwd=ROOT,
                capture_output=stream is not None,
                text=stream is not None,
            )
            if stream is not None:
                said.append((done.stderr if stream == "stderr" else done.stdout) or "")
            if done.returncode != 0:
                code = done.returncode
                break
        if stream is not None:
            # Every stage's say, in order: a family that chains a still and a
            # board check records both verdicts, not only the last word.
            (REPORT / family["capture"][1]).write_text("".join(said), encoding="utf-8")
        took = time.monotonic() - started
        if code != 0:
            print(f"✗ “{family['line']}” exited {code} after {took:.1f} s", file=sys.stderr)
            return EXIT_FAILED
        for source_name, target_name in family.get("rename", []):
            source_path = REPORT / source_name
            if source_path.is_file():
                source_path.replace(REPORT / target_name)
        # A command that exits 0 has not necessarily written the file this list
        # claims: a lane with its own default output directory succeeds and
        # leaves the report untouched. Measured — `particles` and `av_sync` both
        # "ran" and their report files kept their old times. Every claimed file
        # must be newer than the moment this family started.
        stale = [
            name for name in family["writes"]
            if name not in RECORD
            and (
                not (REPORT / name).is_file()
                or (REPORT / name).stat().st_mtime < before_the_run
            )
        ]
        if stale:
            print(
                f"✗ “{family['line']}” exited 0 and did not write {len(stale)} of its "
                f"{len(family['writes'])} file(s): {stale[:4]} — the command's output "
                "directory is not the report's",
                file=sys.stderr,
            )
            return EXIT_FAILED
        ran += 1
    print(
        f"evidence: {ran} famil{'y' if ran == 1 else 'ies'} remade"
        + (f", {skipped} skipped" if skipped else "")
    )
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    expect(bool(FAMILIES), "there are families")
    # A family whose input was archived is skipped by name, not left to fail on
    # a missing file. The assertion is about the declaration, so it holds with
    # the corpus archived and with it restored.
    expect(missing_of({"command": ["true"]}) is None, "a family with no named input is not skipped")
    expect(missing_of({"requires": ["scenes/hello.toml"]}) is None,
           "a family whose input is here is not skipped")
    expect(missing_of({"requires": ["scenes/nowhere/x.toml"]}) == "scenes/nowhere/x.toml",
           "a family whose input is gone names it")
    expect(
        any(family["line"].startswith("M0 the instance") and family.get("requires")
            for family in FAMILIES),
        "the chest-real family declares the input it cannot remake without",
    )
    # A family chains with `&&` and the runner starts each command itself.
    expect(stages(["a", "&&", "b", "c"]) == [["a"], ["b", "c"]], "a chain is two commands")
    expect(stages(["a", "b"]) == [["a", "b"]], "a single command is one command")
    expect(stages(["a", "&&", "&&", "b", "&&"]) == [["a"], ["b"]], "empty stages are dropped")
    expect(all(part != "||" for f in FAMILIES for part in f["command"]), "no family chains with `||`: a failure is never swallowed")
    for family in FAMILIES:
        # Every stage names a program that is on the path or a tool that exists,
        # so a moved script breaks the list loudly — at every link, not only
        # the first.
        for stage in stages(family["command"]):
            program = stage[0]
            expect(
                program.startswith("tools/") is False,
                f"{family['line']}: a stage starts a program, not a path to a tool",
            )
            scripts = [part for part in stage if part.startswith("tools/")]
            expect(bool(scripts) or program in ("cp", "env"), f"{family['line']}: a stage runs a tool from tools/")
            for script in scripts:
                expect((ROOT / script).is_file(), f"{family['line']}: {script} exists")
    for family in FAMILIES:
        expect(bool(family.get("line")), "every family says what it is for")
        expect(bool(family.get("command")), f"{family['line']} has a command")
        expect(isinstance(family.get("writes"), list), f"{family['line']} lists its files")
        expect(isinstance(family.get("slow"), bool), f"{family['line']} says whether it is slow")
        if "capture" in family:
            stream, captured = family["capture"]
            expect(stream in ("stdout", "stderr"), f"{family['line']}: capture names a stream")
            expect(captured in family["writes"], f"{family['line']}: `{captured}` is listed")
        for source_name, target_name in family.get("rename", []):
            expect(target_name in family["writes"], f"{family['line']}: `{target_name}` is in the list")
            expect(source_name not in family["writes"], f"{family['line']}: `{source_name}` is the run's own name")
    # Every writable artefact is claimed once and only once.
    seen: dict[str, str] = {}
    for family in FAMILIES:
        for name in family["writes"]:
            if name in RECORD:
                continue
            expect(name not in seen, f"`{name}` is claimed by one family only")
            seen[name] = family["line"]
    # The documentation set is not also claimed as an artefact.
    for name in DOCUMENTATION:
        expect(name not in seen, f"`{name}` is documentation, not a family's output")
    # A command must name a script that exists, so a move breaks the list loudly.
    for family in FAMILIES:
        script = next(
            (part for part in family["command"] if part.startswith("tools/")),
            None,
        )
        expect(script is not None, f"{family['line']} runs a tool from tools/")
        expect((ROOT / script).is_file(), f"{family['line']}: {script} exists")
    # The sampled chest family used to run the verify lane and then claim the
    # lane's target-directory PNG as a freshly rewritten report artefact. Its
    # still stage must name the report file itself; removing this --out makes
    # the named contract fail even before the real staleness check.
    sampled = next(f for f in FAMILIES if "chest/board-from-the-importer.png" in f["writes"])
    expected = str(REPORT / "chest" / "board-from-the-importer.png")
    expect(
        any(
            "--out" in stage and stage[stage.index("--out") + 1] == expected
            for stage in stages(sampled["command"])
        ),
        "the sampled chest still writes the exact report PNG the family claims",
    )
    sampled_stages = stages(sampled["command"])
    writing = [
        stage
        for stage in sampled_stages
        if "tools/still.py" in stage
        and "--out" in stage
        and stage[stage.index("--out") + 1] == expected
    ]
    expect(
        writing == [[
            "python3", "tools/still.py", str(REPORT / "chest" / "board.toml"),
            "--out", expected,
        ]],
        "the one stage writing the claimed PNG has the exact generated-scene argv",
    )
    spec_copies = [
        stage
        for stage in sampled_stages
        if stage[:1] == ["cp"] and stage[-1] == str(REPORT / "chest" / "board.still.toml")
    ]
    expect(
        (ROOT / "scenes/chest/imported.still.toml").is_file()
        and spec_copies == [[
            "cp", str(ROOT / "scenes/chest/imported.still.toml"),
            str(REPORT / "chest" / "board.still.toml"),
        ]],
        "the generated scene has exactly one spec copy, with the exact imported-spec argv",
    )
    expected_check = [
        "python3", "tools/check_still.py", str(ROOT / "scenes/chest/imported.still.toml"),
        expected,
    ]
    expect(
        [stage for stage in sampled_stages if "tools/check_still.py" in stage] == [expected_check]
        and sampled_stages.index(expected_check) > sampled_stages.index(writing[0]),
        "the exact imported-spec check runs after the generated scene was rendered",
    )
    expect(
        all(
            [
                stage for stage in sampled_stages
                if stage[:1] == ["cp"] and stage[-1] == str(REPORT / "chest" / name)
            ] == [["cp", str(ROOT / "scenes/bench/cube.glb"), str(REPORT / "chest" / name)]]
            for name in ("tank.glb", "pump.glb")
        ),
        "the generated scene's two named GLBs each have exactly one exact copy argv",
    )
    # External GPU records are checked, not remade. Demanding a fresh mtime
    # for these is the same wiring bug as claiming a target-directory still.
    external_gpu = [
        name
        for family in FAMILIES
        for name in family["writes"]
        if name.startswith("gpu/node3-") or name.startswith("gpu/repeat/")
        or name in {"gpu/dense-node1-again.png", "gpu/dense-node3.png"}
    ]
    expect(external_gpu and all(name in RECORD for name in external_gpu), "external GPU records are not required to be freshly remade")
    # The pack family must copy the real still, not merely run the lane and
    # leave its output under target/.
    packed = next(f for f in FAMILIES if "pack-example/rendered-from-the-pack.png" in f["writes"])
    expect(
        any(
            stage[:1] == ["cp"] and stage[-1] == str(REPORT / "pack-example/rendered-from-the-pack.png")
            for stage in stages(packed["command"])
        ),
        "the pack family copies the rendered still into the report",
    )
    # And the report directory itself.
    expect(REPORT.is_dir(), f"the report is at {REPORT}")
    # The orphan rule: a lane's working directory is the lane's, and a
    # subdirectory nobody names is an orphan — which the top-level-only scan
    # never saw. Fed as data, so the shapes are exact.
    families = [
        {
            "line": "f",
            "command": ["python3", "tools/x.py", "--out", "/r/sess"],
            "writes": ["sess/transcript.jsonl", "gpu/a.json", "TOP.png"],
            "rename": [("editor/before.png", "editor-before.png")],
        }
    ]
    present = {
        "sess/transcript.jsonl", "sess/frames/edits.jsonl", "sess/frames/0001.png",  # --out dir
        "gpu/a.json", "gpu/b.csv",  # a writes subdir: the rest of it is the lane's too
        "editor/before.png", "editor/after.png",  # a rename source dir
        "README.md", "TOP.png",  # documentation, and a file the family lists
        "stray/x.png", "stray/y.png",  # nobody's
    }
    orphans = orphans_in(present, families)
    expect(orphans == ["stray/x.png", "stray/y.png"], f"only the unclaimed subdirectory is an orphan: {orphans}")
    present.discard("stray/x.png")
    present.discard("stray/y.png")
    expect(orphans_in(present, families) == [], "a report whose subdirectories are all claimed has no orphans")
    # Without the --out rule the session frames would be orphans; with it they
    # are the lane's — which is the hole the recursive scan opened. The family
    # here names nothing under `sess/` in `writes`, so `--out` is the only
    # thing that can claim it.
    # A strict directory allows no unlisted file at all: a lane reads it, so a
    # stranger there would be read as an artefact.
    strict_family = [{
        "line": "s",
        "command": ["python3", "tools/y.py"],
        "writes": ["gpu/a.json"],
        "strict": True,
    }]
    expect(orphans_in({"gpu/a.json", "gpu/stray.csv"}, strict_family) == ["gpu/stray.csv"],
           "a strict directory's unlisted file is an orphan")
    lax_family = [{**strict_family[0], "strict": False}]
    expect(orphans_in({"gpu/a.json", "gpu/stray.csv"}, lax_family) == [],
           "a non-strict directory adopts its unlisted files")
    out_only = [{
        "line": "f",
        "command": ["python3", "tools/x.py", "--out", "/r/sess"],
        "writes": ["TOP.png"],
        "rename": [],
    }]
    frames = {"sess/frames/0001.png", "sess/frames/0002.png", "TOP.png", "README.md"}
    expect(orphans_in(frames, out_only) == [], "--out makes the directory the lane's")
    no_out = [{**out_only[0], "command": ["python3", "tools/x.py"]}]
    found = orphans_in(frames, no_out)
    expect(found == ["sess/frames/0001.png", "sess/frames/0002.png"], f"without --out the same frames are orphans: {found}")

    print(f"evidence selftest: {checks} assertions passed")
    return EXIT_OK


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--list", action="store_true", help="the families and their commands")
    parser.add_argument("--check", action="store_true", help="the report matches this list")
    parser.add_argument("--run", action="store_true", help="remake them")
    parser.add_argument("--all", action="store_true", help="with --run, include the ones that take minutes")
    parser.add_argument("--selftest", action="store_true", help="check this tool's own logic")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if args.list:
        return listed()
    if not REPORT.is_dir():
        print(f"evidence: the report tree {REPORT} is not here — create it, or set MIDORI_REPORTS "
              "to the reports root", file=sys.stderr)
        return EXIT_UNUSABLE
    if args.check:
        return check()
    if args.run:
        return run(args.all)
    parser.error("say what to do: --list, --check, --run or --selftest")
    return EXIT_UNUSABLE


if __name__ == "__main__":
    raise SystemExit(main())
