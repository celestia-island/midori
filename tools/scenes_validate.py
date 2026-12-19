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
    python3 tools/scenes_validate.py --root elsewhere/scenes [--root another]

What is checked, for every `*.toml` under the two roots — `scenes/` and
`packages/midori-web/scenes/` — that is a scene document:

  * `midori validate` exits 0;
  * it names the same scene id the file's top-level `id = "..."` line does — a
    document whose id and body disagree is worse than one that fails outright;
  * `*.still.toml`, `*.board.toml`, `*.av.toml`, `*.session.toml` and
    `*.film.toml` are other documents beside a scene, not scenes, and are
    skipped by name — everything else under a root is held to this check.

A root with no scene document under it is a failure, not a green `0 of 0`: the
web component's scenes stood outside this check for as long as they did
because the one root this tool knew was `scenes/`, and a directory that moves
or is renamed would go the same way.

Exit codes: 0 every scene validates / 1 one did not, or a root is empty /
2 the binary is missing.
"""

from __future__ import annotations

import argparse
from collections.abc import Sequence
import re
import subprocess
import sys
from pathlib import Path

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

# Every root that holds scene documents, in the order they are walked: the
# examples under `scenes/`, then the web component's own. The web root stood
# outside this check until it was listed: two of its documents were parsed by
# `midori-web`'s unit tests as track fixtures and the third only checked for
# existing, and none of the three went through `midori validate`.
SCENES = Path("scenes")
WEB_SCENES = Path("packages/midori-web/scenes")
ROOTS = (SCENES, WEB_SCENES)
# Beside a scene live documents that are not scenes: shot lists, comparison
# boards, video timelines, recorded MCP sessions and film strips. Everything
# else under a root must be a scene — that is the point, because the defect
# this guards against was a scene that lost its `schema` and `nodes`.
OTHERS = (".still.toml", ".board.toml", ".av.toml", ".session.toml", ".film.toml")


def scene_files(roots: Path | Sequence[Path] = ROOTS) -> list[Path]:
    """Every file that means to be a scene document, in a stable order.

    One root or several: each is walked in turn and sorted within itself, and
    the roots keep the order given, so the default is every example under
    `scenes/` followed by the web component's scenes.
    """
    if isinstance(roots, (str, Path)):
        roots = (roots,)
    found: list[Path] = []
    for root in roots:
        found.extend(
            path
            for path in sorted(Path(root).rglob("*.toml"))
            if not path.name.endswith(OTHERS)
        )
    return found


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

    # `declared_id` reads the web component's turn scene past its comment
    # header and its nodes' ids: the shipped document, not a fixture.
    # MUT:turn-scene-loses-its-id — deleting its `id = "cube-turn"` line reds
    # this (the reader then answers None).
    turn = (WEB_SCENES / "cube-turn.toml").read_text(encoding="utf-8")
    expect(declared_id(turn) == "cube-turn", f"the web turn scene's id is read, not {declared_id(turn)!r}")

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

    # Two roots: each is walked, the checklists are skipped in both, and the
    # first root's documents come before the second's.
    # MUT:first-root-only — walking only the first root reds the first expect
    # (the web file goes missing); MUT:sorted-across-roots — sorting the found
    # list across both roots reds it too (`packages` sorts before `scenes`).
    with tempfile.TemporaryDirectory() as temporary:
        base = Path(temporary)
        native, web = base / "scenes", base / "packages" / "midori-web" / "scenes"
        (native / "deep").mkdir(parents=True)
        web.mkdir(parents=True)
        (native / "b.toml").write_text('schema = 1\nid = "b"\n')
        (native / "deep" / "a.toml").write_text('schema = 1\nid = "a"\n')
        (web / "cube.toml").write_text('schema = 1\nid = "cube"\n')
        (web / "side.still.toml").write_text("moments = [0.0]\n")
        found = [path.relative_to(base) for path in scene_files([native, web])]
        expect(found == [Path("scenes/b.toml"), Path("scenes/deep/a.toml"),
                        Path("packages/midori-web/scenes/cube.toml")],
               f"both roots are walked, the first before the second, each sorted ({found})")
        expect(scene_files(web) == [web / "cube.toml"], "one root is still one root")

    # The shipped tree, read through the defaults. This runs from the
    # repository root, which is where the justfile and `tools/gate.py` run it.
    # MUT:native-root-only — ROOTS back to `(SCENES,)` reds both expects below
    # (the turn scene goes missing, and the sum is three short);
    # MUT:web-root-first — `(WEB_SCENES, SCENES)` reds the sum (the order).
    everything = scene_files()
    expect(WEB_SCENES / "cube-turn.toml" in everything,
           "the web component's turn scene is among the documents checked")
    native, web = scene_files(SCENES), scene_files(WEB_SCENES)
    # 131 under `scenes/` and 3 under the web root when this was written. The
    # figures move with every scene added, so what is held here is the sum and
    # the order, not the counts.
    expect(len(native) > 10, f"the tree has scenes to check, not {len(native)}")
    expect(everything == native + web,
           f"scene_files() is the native root's documents then the web root's "
           f"({len(everything)} against {len(native)} + {len(web)})")

    # `main` on a root of its own: the total on stdout, one line per root on
    # stderr with its count, and a root with nothing under it refused by name.
    # MUT:empty-root-is-green — dropping the empty-root refusal reds the last
    # expect; MUT:root-count-silent — dropping the per-root line reds the third.
    import contextlib
    import io
    with tempfile.TemporaryDirectory() as temporary:
        base = Path(temporary)
        root = base / "scenes"
        root.mkdir()
        (root / "one.toml").write_text('schema = 1\nid = "one"\n')
        fake = base / "midori"
        fake.write_text("#!/bin/sh\necho 'scene `one` (schema 1): 0 node(s)'\n")
        fake.chmod(0o755)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            outcome = main(["--binary", str(fake), "--root", str(root)])
        expect(outcome == EXIT_OK, f"one root with one scene is green, not {outcome}: {err.getvalue()}")
        expect(out.getvalue().rstrip().endswith("scenes-validate: 1 of 1 scene documents validate"),
               out.getvalue())
        expect(f"{root}: 1 scene document(s)" in err.getvalue(), f"each root's count is on stderr, got: {err.getvalue()!r}")
        empty = base / "nowhere"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            outcome = main(["--binary", str(fake), "--root", str(empty)])
        expect(outcome == EXIT_FAILED and f"✗ {empty}: no scene documents" in err.getvalue(),
               f"an empty root is refused by name, not {outcome}: {err.getvalue()}")

    print(f"scenes-validate selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--binary", default=str(Path("target/debug/midori")),
                        help="the midori binary to validate with")
    parser.add_argument("--root", type=Path, action="append", metavar="DIR",
                        help="a directory to walk instead of the two defaults "
                             f"({', '.join(str(root) for root in ROOTS)}); may be given more than once")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    binary = arguments.binary
    if not Path(binary).is_file():
        print(f"scenes-validate: {binary} is not there", file=sys.stderr)
        return EXIT_UNUSABLE
    roots = arguments.root if arguments.root else list(ROOTS)
    per_root = {root: scene_files(root) for root in roots}
    files = scene_files(roots)
    for root, found in per_root.items():
        print(f"scenes-validate: {root}: {len(found)} scene document(s)", file=sys.stderr)
    # A root with nothing under it is how a directory that moved would read:
    # nothing fails, so nothing is reported, and the run is green over a hole.
    empty = [f"{root}: no scene documents under it" for root, found in per_root.items() if not found]
    failed = check(binary, files)
    for failure in empty + failed:
        print(f"✗ {failure}", file=sys.stderr)
    print(f"scenes-validate: {len(files) - len(failed)} of {len(files)} scene documents validate")
    return EXIT_FAILED if empty or failed else EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
