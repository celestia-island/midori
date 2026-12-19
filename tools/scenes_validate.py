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
# The repository root, so the selftest reads the shipped documents by an
# absolute path (the justfile and tools/gate.py run from there, but the
# selftest itself no longer depends on the working directory).
REPO = Path(__file__).resolve().parent.parent

SCENES = Path("scenes")
WEB_SCENES = Path("packages/midori-web/scenes")
ROOTS = (SCENES, WEB_SCENES)
# Beside a scene live documents that are not scenes: shot lists, comparison
# boards, video timelines, recorded MCP sessions and film strips. Everything
# else under a root must be a scene — that is the point, because the defect
# this guards against was a scene that lost its `schema` and `nodes`.
OTHERS = (".still.toml", ".board.toml", ".av.toml", ".session.toml", ".film.toml")


def scene_files(roots: Path | Sequence[Path] | None = None) -> list[Path]:
    """Every file that means to be a scene document, in a stable order.

    One root or several: each is walked in turn and sorted within itself, and
    the roots keep the order given, so the default is every example under
    `scenes/` followed by the web component's scenes. Two roots that reach the
    same file through different spellings of one directory (`scenes` and
    `./scenes`, or a symbolic link) list it once: the walk dedupes on the
    resolved path.
    """
    found: list[Path] = []
    seen: set[Path] = set()
    for root in roots_of(roots):
        for path in sorted(Path(root).rglob("*.toml")):
            # A root given twice, two roots one inside the other, or two
            # spellings of one directory must not make the same document be
            # checked twice: the summary line would claim six where there are
            # three. Resolve before comparing, so `scenes` and `./scenes` match.
            if path.name.endswith(OTHERS):
                continue
            key = path.resolve()
            if key in seen:
                continue
            seen.add(key)
            found.append(path)
    return found


def roots_of(roots: Path | Sequence[Path] | None) -> list[Path]:
    """The roots to walk, in the order given, each named once.

    No roots given (None) means every default root: the examples under
    scenes/ and the web component's own. A repeat is dropped, so the summary
    cannot count one document twice.
    """
    if roots is None:
        given: Sequence[Path] = ROOTS
    elif isinstance(roots, (str, Path)):
        given = (Path(roots),)
    else:
        given = tuple(Path(root) for root in roots)
    ordered: list[Path] = []
    for path in given:
        if path not in ordered:
            ordered.append(path)
    return ordered


def declared_id(text: str) -> str | None:
    """The scene's own `id`, read the way a reader of the file would see it.

    Only a top-level `id = "..."` counts: the value has to appear before any
    table header, because `[window]`, `[camera]` and `[[cameras]]` have an
    `id`-shaped key of their own and none of them is the scene's. Both quote
    styles TOML allows are read, since a document may write either.
    """
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            return None  # a table header: nothing above declared the id
        match = re.match(r"""id\s*=\s*(["'])(.+?)\1""", stripped)
        if match:
            return match.group(2)
    return None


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
    # A table's `id` is not the document's, and TOML allows both quote styles.
    # MUT:table-id-mistaken — narrowing the table-header refusal to
    # `[[nodes]]` alone reds the camera expect below (a camera declared before
    # the nodes would answer 'side'). Refusing nothing at all reds an EARLIER
    # expect instead (`a document with no id of its own reports none`, which
    # then answers 'n' from a node), so the narrowing is what this one pins.
    expect(declared_id('schema = 1\n[[cameras]]\nid = "side"\n[[nodes]]\nid = "n"\n') is None,
           "a camera's id before [[nodes]] is not the document's id")
    expect(declared_id("schema = 1\nid = 'single'\n") == "single",
           "a single-quoted id is read too")

    # `declared_id` reads the web component's turn scene past its comment
    # header and its nodes' ids: the shipped document, not a fixture.
    # MUT:turn-scene-loses-its-id — deleting its `id = "cube-turn"` line reds
    # this (the reader then answers None).
    turn = (REPO / WEB_SCENES / "cube-turn.toml").read_text(encoding="utf-8")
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
        # Two roots where one contains the other: the same document is under
        # both, and must still be listed once — otherwise the summary counts
        # it twice and it is validated twice.
        # MUT:walk-dedup-dropped — dropping the `seen` test in scene_files reds this.
        nested = scene_files([base, native])
        expect(nested == scene_files(base),
               f"a root inside another does not list its documents twice ({nested})")
        # The same directory spelled two ways — once as itself and once
        # through a '.' and a '..' — reaches the same file, and lists it once.
        # MUT:dedupe-by-spelling — comparing `path` (unresolved) instead of
        # `path.resolve()` in `scene_files` reds this.
        respelled = [base, base / "." / ".." / base.name]
        expect(scene_files(respelled) == scene_files(base),
               f"two spellings of one root list its documents once ({scene_files(respelled)})")

    # The default root list itself, which main() uses when nobody names one:
    # the delivery path this whole change is about.
    # MUT:native-root-only — ROOTS back to `(SCENES,)`, and MUT:web-root-first
    # — `(WEB_SCENES, SCENES)`, both red the first expect below (the list of
    # roots main would walk); the shipped-tree sum further down is walked by
    # absolute path and no longer goes through ROOTS.
    # MUT:default-roots-dead — `scene_files()` with no argument answering the
    # current directory instead of ROOTS reds the no-argument expect below.
    expect(roots_of(None) == [SCENES, WEB_SCENES],
           f"the default roots are both, in order ({roots_of(None)})")
    expect(roots_of([SCENES]) == [SCENES], "a named root is the only root")
    expect(roots_of([SCENES, SCENES, WEB_SCENES]) == [SCENES, WEB_SCENES],
           "a root named twice is walked once")
    expect(scene_files([SCENES, SCENES]) == scene_files(SCENES),
           "a repeated root does not list its documents twice")
    # The shipped tree, walked by absolute paths: the selftest must hold from
    # any working directory, not only the repository root. The no-argument
    # walk is checked against the same list, so a default that forgot the
    # second root — or read the working directory — reddens it from anywhere.
    everything = scene_files([REPO / SCENES, REPO / WEB_SCENES])
    with_base = dict(globals())
    try:
        globals()["ROOTS"] = (REPO / SCENES, REPO / WEB_SCENES)
        expect(scene_files() == everything,
               f"the no-argument walk is the default roots ({len(scene_files())})")
    finally:
        globals().clear()
        globals().update(with_base)
    expect(REPO / WEB_SCENES / "cube-turn.toml" in everything,
           "the web component's turn scene is among the documents checked")
    native, web = scene_files(REPO / SCENES), scene_files(REPO / WEB_SCENES)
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
        # The fake answers with the id the document itself declares, so a tree of
        # several documents passes the id cross-check and the test is about the
        # roots, not the fixture. It is Python, not sh: a backtick inside a shell
        # double-quoted string is command substitution, and the id would be run.
        fake.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "lines = open(sys.argv[2], encoding='utf-8').read().splitlines()\n"
            "name = next(line.split('=', 1)[1].strip().strip(chr(34)) for line in lines if line.startswith('id ='))\n"
            "print('scene ' + chr(96) + name + chr(96) + ' (schema 1): 0 node(s)')\n"
        )
        fake.chmod(0o755)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            outcome = main(["--binary", str(fake), "--root", str(root)])
        expect(outcome == EXIT_OK, f"one root with one scene is green, not {outcome}: {err.getvalue()}")
        expect(out.getvalue().rstrip().endswith("scenes-validate: 1 of 1 scene documents validate"),
               out.getvalue())
        expect(f"{root}: 1 scene document(s)" in err.getvalue(), f"each root's count is on stderr, got: {err.getvalue()!r}")
        # main() with no --root at all: the default path, over a tree whose two
        # roots each hold one document.
        # MUT:default-roots-ignored — walking only the first root reds this, and
        # so does files = per_root[roots[0]] (the total goes to 1).
        native, web = base / "native", base / "web"
        native.mkdir()
        web.mkdir()
        (native / "one.toml").write_text('schema = 1\nid = "one"\n')
        (web / "two.toml").write_text('schema = 1\nid = "two"\n')
        out, err = io.StringIO(), io.StringIO()
        saved_roots, saved_scenes, saved_web = ROOTS, SCENES, WEB_SCENES
        try:
            globals()["SCENES"], globals()["WEB_SCENES"] = native, web
            globals()["ROOTS"] = (native, web)
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                outcome = main(["--binary", str(fake)])
        finally:
            globals()["ROOTS"] = saved_roots
            globals()["SCENES"], globals()["WEB_SCENES"] = saved_scenes, saved_web
        expect(outcome == EXIT_OK, f"the default roots are green, not {outcome}: {err.getvalue()}")
        expect(out.getvalue().rstrip().endswith("scenes-validate: 2 of 2 scene documents validate"),
               f"both default roots are walked ({out.getvalue()!r})")
        empty = base / "nowhere"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            outcome = main(["--binary", str(fake), "--root", str(empty)])
        expect(outcome == EXIT_FAILED and f"✗ {empty}: no scene documents" in err.getvalue(),
               f"an empty root is refused by name, not {outcome}: {err.getvalue()}")
        # An empty root beside a full one is still a failure: the hole would be
        # hidden by the other root's count. MUT:empty-root-beside-full — taking
        # `empty` out of the return lets this pass.
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            outcome = main(["--binary", str(fake), "--root", str(root), "--root", str(empty)])
        expect(outcome == EXIT_FAILED and f"✗ {empty}: no scene documents" in err.getvalue(),
               f"an empty root beside a full one is refused, not {outcome}: {err.getvalue()}")
        # And when every root is empty the summary line must not read like a
        # pass ("0 of 0 scene documents validate").
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            outcome = main(["--binary", str(fake), "--root", str(empty)])
        expect(outcome == EXIT_FAILED and "no scene documents under any root" in out.getvalue(),
               f"an all-empty run says so instead of 0 of 0: {out.getvalue()!r}")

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
    roots = roots_of(arguments.root)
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
    if not files:
        # "0 of 0 scene documents validate" over a hole reads as a pass to
        # anyone grepping stdout for the word; say what happened instead.
        print("scenes-validate: no scene documents under any root")
        return EXIT_FAILED
    print(f"scenes-validate: {len(files) - len(failed)} of {len(files)} scene documents validate")
    return EXIT_FAILED if empty or failed else EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
