#!/usr/bin/env python3
"""parity_corpus — the three.js parity corpus is not in this tree; this is the way back.

101 upstream three.js example directories and the customer's chest-real board
were moved out of the repository for its first public release, to
`MIDORI_PARITY_CORPUS` (default `/mnt/work/midori-parity-corpus`) — 546 files,
376 MB. Two reasons, and either one would have been enough: 376 MB of binary
payload makes a clone nobody finishes, and `scenes/chest-real` is a real plant
board plus 20 device models exported from a customer's database, production
data that must not be published.

Removing them is only honest if the tree says so. `tools/verify.py` keeps every
parity lane in its list and reports a lane whose scene document is gone as
SKIPPED, naming the missing path and this tool: a lane that quietly disappears
guards nothing, while a lane that says "I cannot run, the corpus is archived, here
is the command" is a fact about the tree.

    python3 tools/parity_corpus.py --status
    python3 tools/parity_corpus.py --restore
    python3 tools/parity_corpus.py --selftest

`--restore` verifies every archived file's sha256 against the `manifest.json`
beside it *before* the first write, so a damaged or substituted archive copies
nothing at all; it then verifies each copy it made. A file already in the tree
with the same bytes is left alone; a file in the tree with other bytes is a
conflict and the whole restore refuses, because overwriting local work to satisfy
a manifest is not a restore. There is no network fetch anywhere here: the corpus
is a local record of one pinned commit of three.js, and fetching a stand-in for it
would measure something else.

`--status` reads the same manifest and reports each moved directory as present,
partial or absent, with the files it is missing. It needs no network and exits 0
as long as the archive can be read — it is a report, not a check.

Exit codes: 0 ok / 1 a hash did not match, a copy did not land, or the tree
conflicts with the manifest / 2 the arguments, the archive or its manifest could
not be used.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import sys
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parent.parent
# Where the corpus was moved to: the development host's data tree. A clone has
# no such directory — MIDORI_PARITY_CORPUS points this tool at another copy, and
# a missing one is reported rather than fetched.
DEFAULT_ARCHIVE = Path(os.environ.get("MIDORI_PARITY_CORPUS", "/mnt/work/midori-parity-corpus"))
MANIFEST_NAME = "manifest.json"

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2


class Unusable(Exception):
    """The archive cannot be read as the thing this tool understands."""


def digest(path: Path) -> str:
    """One file's sha256, read in blocks — these run to hundreds of megabytes."""
    hasher = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            hasher.update(block)
    return hasher.hexdigest()


def relative_path(entry: object) -> str:
    """One manifest entry's path, refused if it could leave the repository."""
    if not isinstance(entry, dict):
        raise Unusable(f"a manifest entry is {type(entry).__name__}, not an object")
    path = entry.get("path")
    if not isinstance(path, str) or not path:
        raise Unusable(f"a manifest entry has no path: {entry!r}")
    pure = PurePosixPath(path)
    if pure.is_absolute() or ".." in pure.parts or path.endswith("/"):
        raise Unusable(f"manifest path `{path}` would leave the repository")
    return str(pure)


def manifest_of(archive: Path) -> list[dict]:
    """The archive's own record of itself, entry by entry.

    Everything the archive claims is checked here rather than where it is used:
    a tool that trusts its input and then copies 546 files has already written
    them by the time it notices.
    """
    path = archive / MANIFEST_NAME
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as error:
        raise Unusable(f"{path} cannot be read ({error})") from None
    try:
        entries = json.loads(text)
    except json.JSONDecodeError as error:
        raise Unusable(f"{path} is not JSON ({error})") from None
    if not isinstance(entries, list) or not entries:
        raise Unusable(f"{path} is not a non-empty list of files")
    seen: set[str] = set()
    for entry in entries:
        relative = relative_path(entry)
        if relative in seen:
            raise Unusable(f"{path} names `{relative}` twice")
        seen.add(relative)
        size = entry.get("bytes")
        if not isinstance(size, int) or isinstance(size, bool) or size < 0:
            raise Unusable(f"`{relative}` has no size in {path}")
        checksum = entry.get("sha256")
        if (
            not isinstance(checksum, str)
            or len(checksum) != 64
            or any(digit not in "0123456789abcdef" for digit in checksum)
        ):
            raise Unusable(f"`{relative}` has no sha256 in {path}")
    return entries


def group_of(relative: str) -> str:
    """The moved directory a file belongs to.

    The archive is laid out exactly as the tree was — `scenes/threejs/<example>/…`
    for the 101 examples, `scenes/<directory>/…` for scenes/chest-real — so the
    group is the first three parts under `scenes/threejs` and the first two
    anywhere else.
    """
    parts = PurePosixPath(relative).parts
    if len(parts) == 1:
        return "."
    if parts[:2] == ("scenes", "threejs") and len(parts) > 3:
        return "/".join(parts[:3])
    return "/".join(parts[:2])


def census(root: Path, entries: list[dict]) -> list[tuple[str, int, int]]:
    """Per moved directory: (name, files the tree has, files the manifest names)."""
    tally: dict[str, list[int]] = {}
    for entry in entries:
        counts = tally.setdefault(group_of(relative_path(entry)), [0, 0])
        counts[1] += 1
        if (root / relative_path(entry)).is_file():
            counts[0] += 1
    return [(name, present, total) for name, (present, total) in sorted(tally.items())]


def faults(archive: Path, entries: list[dict]) -> list[str]:
    """Everything wrong with the archive copy, before the tree is touched."""
    complaints = []
    for entry in entries:
        relative = relative_path(entry)
        source = archive / relative
        if not source.is_file():
            complaints.append(f"{relative}: the archive has no such file")
        elif source.stat().st_size != entry["bytes"]:
            complaints.append(
                f"{relative}: {source.stat().st_size} bytes archived, {entry['bytes']} in the manifest"
            )
        elif digest(source) != entry["sha256"]:
            complaints.append(f"{relative}: the archived sha256 is not the manifest's")
    return complaints


def conflicts(root: Path, entries: list[dict]) -> list[str]:
    """Files the tree already has with other bytes — a restore must not clobber them."""
    complaints = []
    for entry in entries:
        relative = relative_path(entry)
        destination = root / relative
        if destination.is_file() and digest(destination) != entry["sha256"]:
            complaints.append(f"{relative}: the tree's copy is not the archived one")
    return complaints


def restore(archive: Path, root: Path) -> tuple[list[str], int, int]:
    """Copy the archive back under `root`. Returns (complaints, copied, already).

    Every check runs before the first write, so an archive missing one hash or a
    tree holding one edited file copies nothing at all. A restore that half
    happens is worse than one that refuses: the next run cannot tell which half.
    """
    entries = manifest_of(archive)
    complaints = faults(archive, entries) + conflicts(root, entries)
    if complaints:
        return complaints, 0, 0
    copied = already = 0
    for entry in entries:
        relative = relative_path(entry)
        source, destination = archive / relative, root / relative
        if destination.is_file():
            already += 1  # same bytes; `conflicts` has already said so
            continue
        destination.parent.mkdir(parents=True, exist_ok=True)
        try:
            shutil.copyfile(source, destination)
        except OSError as error:
            return complaints + [f"{relative}: could not be written ({error})"], copied, already
        if digest(destination) != entry["sha256"]:
            return complaints + [f"{relative}: the copy does not have the archived sha256"], copied, already
        copied += 1
    return complaints, copied, already


def report(archive: Path, root: Path, entries: list[dict]) -> int:
    """Say which moved directories are in the tree, and what a restore would add."""
    rows = census(root, entries)
    complete = 0
    present_files = 0
    for name, present, total in rows:
        state = "present" if present == total else ("absent" if present == 0 else "partial")
        complete += present == total
        present_files += present
        print(f"{state:<8} {name:<46} {present:>3}/{total} file(s)")
    print(
        f"parity-corpus: {complete} of {len(rows)} directories in the tree, "
        f"{present_files} of {len(entries)} file(s)"
    )
    if complete != len(rows):
        print(
            "parity-corpus: lanes that read them are SKIPPED in tools/verify.py; "
            f"`{sys.executable} tools/parity_corpus.py --restore --archive {archive}` puts them back"
        )
    return EXIT_OK


def selftest() -> int:
    """The logic above, against a corpus small enough to hash in a blink.

    Every control here is a negative one — a tampered archive, an edited tree, a
    path that tries to leave the repository — because a restore that copies 546
    files and says it verified them proves nothing unless something can make it
    refuse.
    """
    import tempfile

    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            print(f"✗ parity-corpus selftest: {what}", file=sys.stderr)
            raise SystemExit(EXIT_FAILED)

    def lay_out(target: Path, pairs: dict[str, bytes]) -> None:
        """Write a corpus and its manifest from the bytes, hashing them here."""
        for name, data in pairs.items():
            path = target / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        write_manifest(target, pairs)

    def write_manifest(target: Path, pairs: dict[str, bytes]) -> None:
        entries = [
            {"path": name, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
            for name, data in sorted(pairs.items())
        ]
        (target / MANIFEST_NAME).write_text(json.dumps(entries), encoding="utf-8")

    files = {
        "scenes/threejs/example-a/model.glb": b"glTF-shaped bytes",
        "scenes/threejs/example-a/reference/t0.png": b"png-shaped bytes",
        "scenes/chest-real/corridor.toml": b'schema = 1\nid = "corridor"\n',
    }

    with tempfile.TemporaryDirectory(prefix="parity-corpus-selftest-") as scratch:
        scratch = Path(scratch)
        archive, tree = scratch / "archive", scratch / "tree"
        lay_out(archive, files)

        # The manifest is read, and its groups are the directories that moved.
        entries = manifest_of(archive)
        expect(len(entries) == len(files), "every archived file is in the manifest")
        expect(
            [name for name, _present, _total in census(tree, entries)]
            == ["scenes/chest-real", "scenes/threejs/example-a"],
            "the moved directories are the manifest's groups",
        )
        expect(group_of("scenes/threejs/example-a/model.glb") == "scenes/threejs/example-a",
               "a file under scenes/threejs belongs to its example")
        expect(group_of("scenes/chest-real/corridor.toml") == "scenes/chest-real",
               "a file directly under scenes/ belongs to that directory")

        # Nothing in the tree yet, so everything is absent.
        expect([present for _name, present, _total in census(tree, entries)] == [0, 0],
               "an empty tree has none of it")

        # The restore copies every file, and the census then says present.
        complaints, copied, already = restore(archive, tree)
        expect(complaints == [] and copied == len(files) and already == 0,
               f"the restore copies the corpus ({complaints}, {copied}, {already})")
        expect((tree / "scenes/chest-real/corridor.toml").read_bytes() == files["scenes/chest-real/corridor.toml"],
               "the bytes that land are the archived ones")
        expect(all(present == total for _name, present, total in census(tree, entries)),
               "and the census reads every directory as present")

        # Running it again touches nothing: a restore is repeatable.
        complaints, copied, already = restore(archive, tree)
        expect(complaints == [] and copied == 0 and already == len(files),
               f"a second restore copies nothing ({complaints}, {copied}, {already})")

        # A tampered archive copies nothing, and leaves no partial tree behind.
        tampered, fresh = scratch / "tampered", scratch / "fresh"
        lay_out(tampered, files)
        (tampered / "scenes/chest-real/corridor.toml").write_bytes(b"schema = 1\nid = \"other\"\n")
        complaints, copied, _already = restore(tampered, fresh)
        expect(copied == 0 and len(complaints) == 1,
               f"one changed byte in the archive refuses the whole restore ({complaints})")
        expect(not (fresh / "scenes").exists(), "and nothing is written before the checks pass")

        # A file in the tree with other bytes is a conflict, not something to clobber.
        edited = scratch / "edited"
        (edited / "scenes/chest-real").mkdir(parents=True)
        (edited / "scenes/chest-real/corridor.toml").write_bytes(b"my own work\n")
        complaints, copied, _already = restore(archive, edited)
        expect(copied == 0 and len(complaints) == 1,
               f"an edited file in the tree refuses the restore ({complaints})")
        expect((edited / "scenes/chest-real/corridor.toml").read_bytes() == b"my own work\n",
               "and the local file still holds what it held")

        # A manifest that would leave the repository, or that is not one, is refused
        # before any file is touched.
        for name, bad in (
            ("../outside.txt", {"path": "../outside.txt", "bytes": 1, "sha256": "0" * 64}),
            ("/etc/passwd", {"path": "/etc/passwd", "bytes": 1, "sha256": "0" * 64}),
            ("no sha256", {"path": "scenes/x/y", "bytes": 1, "sha256": "abc"}),
            ("no size", {"path": "scenes/x/y", "sha256": "0" * 64}),
            ("not an object", ["scenes/x/y"]),
        ):
            hostile = scratch / "hostile"
            hostile.mkdir(exist_ok=True)
            (hostile / MANIFEST_NAME).write_text(json.dumps([bad]), encoding="utf-8")
            try:
                manifest_of(hostile)
            except Unusable:
                expect(True, f"a manifest entry with {name} is refused")
            else:
                expect(False, f"a manifest entry with {name} is refused")

        # The shapes a manifest is not.
        for name, text in (("", "an empty manifest"), ("", "an empty file"), ("not json", "words"),
                           ("{}", "an object"), ("[]", "an empty list")):
            broken = scratch / "broken"
            broken.mkdir(exist_ok=True)
            (broken / MANIFEST_NAME).write_text(text, encoding="utf-8")
            try:
                manifest_of(broken)
            except Unusable:
                expect(True, f"{name!r} is not a manifest")
            else:
                expect(False, f"{name!r} is not a manifest")
        try:
            manifest_of(scratch / "nowhere")
        except Unusable:
            expect(True, "an archive with no manifest is refused")
        else:
            expect(False, "an archive with no manifest is refused")

        # A manifest naming one file twice cannot be acted on once and checked twice.
        twice = scratch / "twice"
        twice.mkdir(exist_ok=True)
        write_manifest(twice, {"scenes/one/a": b"a"})
        entries = manifest_of(twice)
        (twice / MANIFEST_NAME).write_text(json.dumps(entries + entries), encoding="utf-8")
        try:
            manifest_of(twice)
        except Unusable:
            expect(True, "a manifest naming a file twice is refused")
        else:
            expect(False, "a manifest naming a file twice is refused")

    print(f"parity-corpus selftest: {checks} assertions passed")
    return EXIT_OK


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--status", action="store_true",
                        help="name each moved directory as present, partial or absent")
    parser.add_argument("--restore", action="store_true",
                        help="copy the archive back under the tree, verifying every hash")
    parser.add_argument("--archive", type=Path, default=DEFAULT_ARCHIVE,
                        help="where the corpus lives (default: %(default)s)")
    parser.add_argument("--selftest", action="store_true",
                        help="check this tool's own logic, then exit")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    if not arguments.status and not arguments.restore:
        print("parity-corpus: say what to do: --status, --restore or --selftest", file=sys.stderr)
        return EXIT_UNUSABLE
    if arguments.status and arguments.restore:
        print("parity-corpus: --status and --restore are two different questions; ask one",
              file=sys.stderr)
        return EXIT_UNUSABLE
    if not arguments.archive.is_dir():
        print(f"parity-corpus: the archive {arguments.archive} is not here — set MIDORI_PARITY_CORPUS "
              "to the directory holding manifest.json", file=sys.stderr)
        return EXIT_UNUSABLE
    try:
        entries = manifest_of(arguments.archive)
    except Unusable as error:
        print(f"parity-corpus: {error}", file=sys.stderr)
        return EXIT_UNUSABLE
    if arguments.status:
        return report(arguments.archive, ROOT, entries)
    complaints, copied, already = restore(arguments.archive, ROOT)
    for complaint in complaints:
        print(f"✗ {complaint}", file=sys.stderr)
    if complaints:
        left = "" if copied == 0 else f"; {copied} file(s) were restored before it stopped"
        print(f"parity-corpus: {len(complaints)} problem(s), nothing else was restored{left}",
              file=sys.stderr)
        return EXIT_FAILED
    print(
        f"parity-corpus: {copied} file(s) restored and verified, {already} already in place, "
        f"{len(entries)} in the manifest"
    )
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
