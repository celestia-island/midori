#!/usr/bin/env python3
"""scenes_validate — every scene document in the tree must still be a scene.

This exists because I broke one and nothing noticed. Rewriting
`scenes/threejs/perf-tiny/scene.toml`'s header, I replaced a slice that ended
at the end of the file, which deleted `schema`, `[window]` and the nodes. The
gate stayed green — fmt, clippy, tests, deny, the tool selftests — because no
lane and no test reads that file, and the lanes that render scenes only render
the ones they name.

A scene document is checked by `midori validate`: it loads the envelope, runs
the plugins' own validation and prints the nodes it interpreted, with no window
and no asset decode. That is the cheapest check that means "this file is still
a scene".

    python3 tools/scenes_validate.py
    python3 tools/scenes_validate.py --selftest

What is checked, for every `scenes/**/*.toml` that is a scene document:

  * `midori validate` exits 0;
  * it names the same scene id the file's `[id]` line does — a document whose
    id and body disagree is worse than one that fails outright;
  * `*.still.toml`, `*.board.toml`, `*.av.toml`, `*.session.toml` and
    `*.film.toml` are other documents beside a scene, not scenes, and are
    skipped by name — everything else under `scenes/` is held to this check.

Exit codes: 0 every scene validates / 1 one did not / 2 the binary is missing.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

SCENES = Path("scenes")
# Beside a scene live documents that are not scenes: shot lists, comparison
# boards, video timelines, recorded MCP sessions and film strips. Everything
# else under `scenes/` must be a scene — that is the point, because the defect
# this guards against was a scene that lost its `schema` and `nodes`.
OTHERS = (".still.toml", ".board.toml", ".av.toml", ".session.toml", ".film.toml")


def scene_files(root: Path = SCENES) -> list[Path]:
    """Every file that means to be a scene document, in a stable order."""
    return sorted(
        path
        for path in root.rglob("*.toml")
        if not path.name.endswith(OTHERS)
    )


def declared_id(text: str) -> str | None:
    """The scene's own `id`, read the way a reader of the file would see it.

    Only a top-level `id = "..."` counts; `[nodes]` children have their own
    `id` after a `[[nodes]]` header, and those are not the scene's.
    """
    body = text.split("\n[[nodes]]", 1)[0]
    match = re.search(r'^id\s*=\s*"([^"]+)"', body, re.MULTILINE)
    return match.group(1) if match else None


def verdict(report: str, binary: str) -> tuple[bool, str]:
    """Whether `validate`'s output is a document it accepted, and its id."""
    match = re.search(r"^scene `([^`]+)` \(schema (\d+)\)", report, re.MULTILINE)
    if not match:
        return False, report.strip().splitlines()[0] if report.strip() else "no output"
    return True, match.group(1)


def check(binary: str, files: list[Path]) -> list[str]:
    """Every failure, as `path: what`."""
    failures = []
    for path in files:
        try:
            text = path.read_text(encoding="utf-8")
        except OSError as error:
            failures.append(f"{path}: cannot be read ({error})")
            continue
        run = subprocess.run(
            [binary, "validate", str(path)],
            capture_output=True, text=True, timeout=120,
        )
        report = run.stdout + run.stderr
        if run.returncode != 0:
            last = [line for line in report.strip().splitlines() if line.strip()]
            failures.append(f"{path}: validate exited {run.returncode}: {last[-1] if last else 'no output'}")
            continue
        accepted, named = verdict(report, binary)
        if not accepted:
            failures.append(f"{path}: validate exited 0 without naming the scene it read")
            continue
        wanted = declared_id(text)
        if wanted is not None and wanted != named:
            failures.append(f"{path}: the file says id `{wanted}` and validate read `{named}`")
    return failures


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # `verdict` accepts what `midori validate` prints and refuses anything else.
    good = 'scene `perf-tiny` (schema 1): 2 node(s)\nsun  light.directional → midori-light\n'
    expect(verdict(good, "midori") == (True, "perf-tiny"), "a real report is accepted and named")
    expect(verdict("", "midori")[0] is False, "no output is refused")
    expect(verdict("midori: scene `<string>` is not a valid scene document", "midori")[0] is False,
           "a parse error is refused even though it names a scene")

    # `declared_id` reads the document's id, not a node's.
    expect(declared_id('schema = 1\nid = "a"\n') == "a", "the document id is read")
    expect(declared_id('schema = 1\nid = "a"\n[[nodes]]\nid = "n"\n') == "a",
           "a node id after [[nodes]] is not mistaken for the document id")
    expect(declared_id('schema = 1\n[[nodes]]\nid = "n"\n') is None,
           "a document with no id of its own reports none")

    # `scene_files` skips the checklists beside a scene and keeps everything else.
    import tempfile
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        (root / "keep.toml").write_text('schema = 1\nid = "k"\n')
        (root / "side.still.toml").write_text("moments = [0.0]\n")
        (root / "side.board.toml").write_text("moments = [0.0]\n")
        (root / "deep").mkdir()
        (root / "deep" / "also.toml").write_text('schema = 1\nid = "d"\n')
        (root / "side.av.toml").write_text("schema = 1\n")
        (root / "side.session.toml").write_text("schema = 1\n")
        (root / "side.film.toml").write_text("schema = 1\n")
        found = sorted(p.name for p in scene_files(root))
        expect(found == ["also.toml", "keep.toml"],
               f"the other documents are skipped and nesting is not ({found})")

    # The tree this ships with has scenes in it, so a green run means something.
    expect(len(scene_files()) > 10, f"the tree has scenes to check, not {len(scene_files())}")

    print(f"scenes-validate selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--binary", default=str(Path("target/debug/midori")),
                        help="the midori binary to validate with")
    parser.add_argument("--root", type=Path, default=SCENES)
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    binary = arguments.binary
    if not Path(binary).is_file():
        print(f"scenes-validate: {binary} is not there", file=sys.stderr)
        return EXIT_UNUSABLE
    files = scene_files(arguments.root)
    failures = check(binary, files)
    for failure in failures:
        print(f"✗ {failure}", file=sys.stderr)
    print(f"scenes-validate: {len(files) - len(failures)} of {len(files)} scene documents validate")
    return EXIT_FAILED if failures else EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
