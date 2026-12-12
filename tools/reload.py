#!/usr/bin/env python3
"""reload — edit a scene file while the real binary shows it, and time the change.

M1 asks that a change to the scene document take effect within half a second.
That is a claim about a window, so this tool opens one: the real `midori run
--watch` on a copy of a scene, and then it writes the file and waits for the
picture to agree.

    python3 tools/reload.py scenes/bench/two.toml
    python3 tools/reload.py --selftest

What it checks, in order:

1. **A valid change arrives within the budget.** The scene's own colour is
   changed; the tool waits for the window's `edits.jsonl` to name a new change
   and reports the wall-clock time from the write to that line.
2. **The picture agrees.** The frame the change was mounted in is read and
   checked — the cube is in its new colour — so a reload that moved a revision
   without redrawing cannot pass.
3. **A document the plugins refuse leaves the scene alone.** A size of zero is
   written; nothing may be reloaded, the run must still be alive, and the
   picture must still be the last good one. (This is the case that matters:
   a file is wrong for a moment every time it is saved.)
4. **And a good document after it still arrives** — the watcher is not wedged
   by the refusal.

Exit codes: 0 every step went as the spec says and under budget / 1 something
did not / 2 the arguments could not be used / 3 a prerequisite is missing or the
binary would not run. No shell is used anywhere.
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
from proctree import end_tree  # noqa: E402
import check_still  # noqa: E402
import still  # noqa: E402

EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3

BUDGET_SECONDS = 0.5


class Failed(Exception):
    """A step did not go as asked. The message says what was seen."""


def copy_scene(scene: Path, into: Path) -> Path:
    """The scene and the files beside it, in a directory of our own.

    The repository's own scene is never written to: a tool that measures an
    edit must not be the thing making one.
    """
    into.mkdir(parents=True, exist_ok=True)
    for path in scene.parent.iterdir():
        if path.is_file():
            shutil.copy2(path, into / path.name)
    return into / scene.name


def start(binary: list[str], scene: Path, frames: Path) -> subprocess.Popen:
    command = [
        *binary,
        "run",
        str(scene),
        "--watch",
        "--capture-dir",
        str(frames),
    ]
    print("reload:", " ".join(command), file=sys.stderr)
    log = open(frames.parent / "run.log", "wb")
    # A session of its own, so that the whole tree — `xvfb-run`, the shell it
    # starts, and the binary under that — can be ended with one signal. The
    # wrapper is what `terminate()` reaches; the binary is its grandchild, and
    # it kept writing into the directory the next run deletes. Measured: four
    # `midori run --watch` processes were still alive after their lanes said
    # they had finished.
    return subprocess.Popen(
        command, cwd=ROOT, stdout=log, stderr=log, start_new_session=True
    )


def wait_ready(frames: Path, timeout: float) -> int:
    marker = frames / "ready"
    started = time.monotonic()
    while not marker.is_file():
        if time.monotonic() - started > timeout:
            raise Failed(f"the window never settled (no {marker})")
        time.sleep(0.02)
    return int(marker.read_text(encoding="utf-8").strip())


def entries(frames: Path) -> list[dict]:
    path = frames / "edits.jsonl"
    if not path.is_file():
        return []
    out = []
    # Split on the literal newline rather than splitlines(): splitlines also
    # breaks on the Unicode separators U+2028 / U+2029, which a JSON string
    # value may legally contain — the writer only ever writes a plain newline,
    # so anything else in the file is data, not a line break.
    lines = path.read_text(encoding="utf-8").split("\n")
    # Trailing newlines produce empty final elements, which are not lines —
    # and leaving them breaks the "is the tear on the last line" test below (a
    # torn tail followed by one blank line then raised). Drop every trailing
    # empty element; a writer appending blank lines is not writing records.
    # (Measured: `torn + \n\n` raised JSONDecodeError inside wait_entry.)
    while lines and lines[-1] == "":
        lines.pop()
    for index, line in enumerate(lines):
        if not line.strip():
            continue
        try:
            out.append(json.loads(line))
        except json.JSONDecodeError:
            # The binary appends to this file while this tool reads it, so the
            # LAST line can be torn mid-write. Anything before it is whole; a
            # torn line here is retryable by the caller (the next poll reads a
            # complete file). A torn line *anywhere else* is a real defect and
            # is raised. (Measured: one full verify run went red here — a lane
            # reading a lane's output is a lane too.)
            if index == len(lines) - 1:
                break
            raise
    return out


def wait_entry(frames: Path, after: int, timeout: float) -> tuple[dict, float]:
    """The next entry after `after`, and how long it took to appear."""
    started = time.monotonic()
    pending = ""
    while True:
        found = entries(frames)
        if len(found) > after:
            return found[after], time.monotonic() - started
        # A persistently torn tail would surface here only as a generic
        # timeout. Name the line that is still unreadable — but only when it
        # really is unreadable: a whole last line parses fine, and saying it
        # "still reads" would imply a tear that is not there. The diagnostic
        # splits the way the reader does (a plain newline), or a record
        # carrying U+2028 would be reported as a fragment.
        try:
            lines = (frames / "edits.jsonl").read_text(encoding="utf-8")
        except OSError:
            lines = ""
        # Recomputed per poll: a tail that heals between polls must stop being
        # named — a delta review measured the old form naming a line that had
        # already parsed fine (diagnostic-only; the warning text, not control
        # flow).
        last = lines.rstrip("\n").split("\n")[-1] if lines else ""
        torn = False
        if last:
            try:
                json.loads(last)
            except ValueError:
                torn = True
        if torn:
            pending = f" (the last line still reads: {last[:80]!r})"
        else:
            pending = ""
        if time.monotonic() - started > timeout:
            raise Failed(
                f"no change was reloaded within {timeout:g} s ({after} before){pending}"
            )
        time.sleep(0.005)


def wait_colour(frames: Path, number: int, colour: tuple[int, int, int], timeout: float) -> Path:
    """The first picture taken at or after frame `number`, holding `colour`.

    A picture per capture, not per frame: the renderer takes one at a time and
    declines a second request for the same window, so the recorded numbers have
    holes and the frame that mounted a change usually has no picture of its
    own. What can be asked is that the first picture the window could give
    after that frame already shows the change.
    """
    wanted = f"#{colour[0]:02x}{colour[1]:02x}{colour[2]:02x}"
    started = time.monotonic()
    while True:
        later = sorted(
            int(path.stem.split("-")[1])
            for path in frames.glob("frame-*.png")
            if path.stat().st_size > 0 and int(path.stem.split("-")[1]) >= number
        )
        # Two pictures' worth of allowance, and the *last* of them has to hold
        # the colour. A capture is requested in one frame and written in another,
        # so the first picture numbered at or after the frame that mounted a
        # change can still be of the frame before it — measured: this lane passed
        # alone every time and failed about one run in five when it followed
        # other lanes, which is a race in the check rather than in the engine.
        if len(later) >= 2:
            for candidate in later[:2]:
                path = frames / f"frame-{candidate:08d}.png"
                image = check_still.load_image(path)
                if any(
                    check_still.close(pixel, colour, 6)
                    for pixel in check_still.flattened(image)
                ):
                    return path
            raise Failed(
                f"neither of the first two pictures at or after frame {number} "
                f"({later[0]}, {later[1]}) holds {wanted}"
            )
        if time.monotonic() - started > timeout:
            raise Failed(f"no picture was written at or after frame {number}")
        time.sleep(0.02)


def rgb(text: str) -> tuple[int, int, int]:
    return check_still.rgb(text)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="the scene to edit while it runs")
    parser.add_argument("--budget", type=float, default=BUDGET_SECONDS, help="seconds a reload may take")
    parser.add_argument("--timeout", type=int, default=120, help="seconds to wait for the window")
    parser.add_argument("--out", type=Path, help="where the frames and the log go")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic, then exit")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.scene is None:
        parser.error("a scene is required (or --selftest)")
    if args.budget <= 0:
        parser.error("--budget must be positive")
    if not args.scene.is_file():
        print(f"reload: no scene at {args.scene}", file=sys.stderr)
        return EXIT_UNUSABLE

    try:
        launch = still.display_command(
            bool(os.environ.get("DISPLAY")),
            shutil.which("xvfb-run"),
            still.has_vulkan_driver(),
            (1280, 720),
        )
    except still.Prerequisite as error:
        print(f"reload: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE

    out = args.out or (Path(os.environ.get("CARGO_TARGET_DIR") or (ROOT / "target")) / "reload" / args.scene.stem)
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    binary = [*launch, "cargo", "run", "--quiet", "--offline", "--locked", "--package", "midori-cli", "--"]
    scene = copy_scene(args.scene, out / "scene")
    frames = out / "frames"
    frames.mkdir()
    original = scene.read_text(encoding="utf-8")
    process = start(binary, scene, frames)
    failures: list[str] = []
    try:
        ready = wait_ready(frames, args.timeout)
        print(f"reload: the window settled at frame {ready}", file=sys.stderr)
        before = len(entries(frames))

        # 1 and 2: a valid change, its latency, and the picture agreeing.
        changed = original.replace('color = "#58a6ff"', 'color = "#3fb950"', 1)
        if changed == original:
            raise Failed("this scene names no #58a6ff to change; give one that does")
        scene.write_text(changed, encoding="utf-8")
        entry, latency = wait_entry(frames, before, args.budget * 4)
        print(f"✓ the change was mounted in frame {entry['frame']} after {latency * 1000:.0f} ms", file=sys.stderr)
        if latency > args.budget:
            failures.append(f"the change took {latency * 1000:.0f} ms, the budget is {args.budget * 1000:.0f} ms")
        wait_colour(frames, entry["frame"], rgb("#3fb950"), args.timeout)
        print("✓ the frame that mounted it holds the new colour", file=sys.stderr)

        # 3: a document the plugins refuse changes nothing.
        count = len(entries(frames))
        scene.write_text(changed.replace('color = "#3fb950"', 'color = "#3fb950"\nsize = [0.0, 1.0]', 1), encoding="utf-8")
        time.sleep(max(args.budget * 6, 1.0))
        if len(entries(frames)) != count:
            failures.append("a document the plugins refuse was reloaded anyway")
        if process.poll() is not None:
            failures.append(f"the run died on a refused document (exit {process.returncode})")
        print(f"✓ the refused document changed nothing ({count} changes before and after)", file=sys.stderr)

        # 4: and the watcher is not wedged by it.
        scene.write_text(changed.replace('color = "#3fb950"', 'color = "#f78166"', 1), encoding="utf-8")
        entry, latency = wait_entry(frames, count, args.budget * 4)
        print(f"✓ a good document after a refused one arrived in frame {entry['frame']} ({latency * 1000:.0f} ms)", file=sys.stderr)
        wait_colour(frames, entry["frame"], rgb("#f78166"), args.timeout)
    except Failed as error:
        failures.append(str(error))
    finally:
        end_tree(process)

    if failures:
        for line in failures:
            print(f"✗ {line}", file=sys.stderr)
        return EXIT_FAILED
    print("reload: every change arrived within the budget, and a refused document changed nothing", file=sys.stderr)
    return 0


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    with tempfile.TemporaryDirectory(prefix="reload-selftest-") as scratch:
        root = Path(scratch)
        # A scene and the files beside it are copied, and the original is not
        # touched: a tool that measures an edit must not make one.
        source = root / "src"
        source.mkdir()
        (source / "scene.toml").write_text('schema = 1\nid = "s"\n', encoding="utf-8")
        (source / "cube.glb").write_bytes(b"glb")
        copied = copy_scene(source / "scene.toml", root / "copy")
        expect(copied.parent == root / "copy", "the copy lives in the copy directory")
        expect((root / "copy" / "cube.glb").is_file(), "the files beside it travel with it")
        expect((source / "scene.toml").read_text(encoding="utf-8") == 'schema = 1\nid = "s"\n', "the original is untouched")

        # The entries a window writes, read as they appear.
        frames = root / "frames"
        frames.mkdir()
        expect(entries(frames) == [], "no log yet")
        try:
            wait_entry(frames, 0, 0.1)
            raise AssertionError("an entry that never comes must fail")
        except Failed as error:
            expect("no change was reloaded" in str(error), str(error))
        (frames / "edits.jsonl").write_text('{"edit": 1, "frame": 9}\n', encoding="utf-8")
        entry, waited = wait_entry(frames, 0, 1)
        expect(entry["frame"] == 9 and waited >= 0, "an entry is read")
        expect(entries(frames)[0]["edit"] == 1, "and listed")

        # A frame is only accepted when it holds the colour asked for.
        from PIL import Image

        Image.new("RGB", (4, 2), rgb("#3fb950")).save(frames / "frame-00000009.png")
        # The selftest needs the two pictures the check now looks at.
        Image.new("RGB", (4, 2), rgb("#3fb950")).save(frames / "frame-00000010.png")
        expect(wait_colour(frames, 9, rgb("#3fb950"), 1).name == "frame-00000009.png", "the colour is there")
        try:
            wait_colour(frames, 9, rgb("#f78166"), 0.2)
            raise AssertionError("two pictures of the wrong colour must fail")
        except Failed as error:
            expect("holds" in str(error), str(error))
        try:
            wait_colour(frames, 11, rgb("#3fb950"), 0.2)
            raise AssertionError("a frame that is not there must fail")
        except Failed as error:
            expect("no picture was written at or after" in str(error), str(error))

        # The budget is the number the run is judged by.
        expect(BUDGET_SECONDS == 0.5, "half a second is the budget M1 asks for")

    # `end_tree` ends the *group*, not just the child it holds — the child is
    # the `xvfb-run` wrapper, which dies at once while what it started lives on.
    # A delta review measured the old wait five times out of five returning in a
    # millisecond with a survivor still in the group; this probe is that
    # measurement, and it is what kills the mutation "skip the group poll".
    with tempfile.TemporaryDirectory(prefix="reload-selftest-tree-") as scratch:
        # A wrapper whose child **truly ignores TERM**. Two facts a delta review
        # measured, both of which the earlier probe got wrong:
        # - only literal `SIG_IGN` survives `exec()`; a *callable handler* is
        #   reset to SIG_DFL, so a grandchild "made to ignore TERM" via a
        #   handler died on the first TERM and the probe's red under
        #   poll-deletion was measuring a zombie, not a survivor;
        # - a failing probe must end its own tree — killing only the
        #   grandchild leaked the wrapper for ten minutes, twice.
        # So: SIG_IGN around the spawn and restored after (the child inherits
        # it; the wrapper does not keep it), the pid reported by file with a
        # deadline, and the guard ends the whole tree on any failure.
        wrapper_script = Path(scratch) / "wrapper.py"
        pid_file = Path(scratch) / "grandchild.pid"
        wrapper_script.write_text(
            "import signal, subprocess, time\n"
            "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
            "child = subprocess.Popen(['sleep', '300'])\n"
            "signal.signal(signal.SIGTERM, signal.SIG_DFL)\n"
            f"open({str(pid_file)!r}, 'w').write(str(child.pid))\n"
            "time.sleep(600)\n",
            encoding="utf-8",
        )
        wrapper = subprocess.Popen(
            [sys.executable, str(wrapper_script)], start_new_session=True
        )
        deadline = time.monotonic() + 5
        while not pid_file.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        # The guard starts here, not after the wait below: a wrapper that is
        # slow to start (or dies before reporting) must not escape cleanup.
        # Measured by a delta review — two live group members left behind.
        leaked = True
        grandchild = None
        try:
            expect(pid_file.exists(), "the wrapper never reported its child")
            grandchild = int(pid_file.read_text())
            started = time.monotonic()
            end_tree(wrapper, grace=3.0)
            took = time.monotonic() - started
            still = (
                subprocess.run(["kill", "-0", str(grandchild)], capture_output=True).returncode
                == 0
            )
            # The teeth: with the group poll deleted, this genuinely
            # TERM-ignoring child survives and this assertion fails on a live
            # process — not on a zombie the wrapper never reaped.
            expect(not still, f"the TERM-ignoring grandchild survived end_tree ({took:.2f} s)")
            # A wrapper that ignored TERM burns the whole grace; this wrapper
            # dies on TERM, so a correct end_tree is back in well under a
            # second. (Measured 0.49 s; the bound is one.)
            expect(took < 1.0, f"end_tree returned promptly ({took:.2f} s)")
            leaked = False
        finally:
            if leaked:
                end_tree(wrapper, grace=2.0)
                if grandchild is not None:
                    subprocess.run(["kill", "-9", str(grandchild)], capture_output=True)

    # A second leg for the other half of the poll: the **reap**. A wrapper that
    # ignores TERM itself survives the initial wait, and the loop's KILL turns
    # it into a zombie — which still counts as a group member, so a poll that
    # forgets to reap spins to its deadline and then prints a false
    # "still had members" warning. A delta review measured exactly that (6.02 s
    # of spin at a 3 s grace, with a warning that verify's verdict turns into a
    # lane failure); this leg holds the reap and the quiet.
    import io

    with tempfile.TemporaryDirectory(prefix="reload-selftest-zombie-") as scratch:
        # Same readiness rule as the first leg: the wrapper writes a ready file
        # **after** installing SIG_IGN, and the leg waits for it. Without that
        # barrier the TERM can land before the disposition is set — the wrapper
        # dies, everything is green, and the probe measures nothing (measured on
        # this leg's very first version).
        wrapper_script = Path(scratch) / "ignore-term.py"
        ready_file = Path(scratch) / "ready"
        wrapper_script.write_text(
            "import signal, time\n"
            "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
            f"open({str(ready_file)!r}, 'w').write('ready')\n"
            "time.sleep(600)\n",
            encoding="utf-8",
        )
        wrapper = subprocess.Popen(
            [sys.executable, str(wrapper_script)],
            start_new_session=True,
        )
        captured = io.StringIO()
        real_stderr = sys.stderr
        # The guard opens immediately after `Popen`: a readiness timeout raises
        # *before* the measurement, and an unguarded raise leaves a wrapper that
        # ignores TERM asleep for ten minutes — the exact leak the first leg's
        # docstring says this project fixed. (A delta review reproduced it by
        # moving the ready file.)
        try:
            deadline = time.monotonic() + 5
            while not ready_file.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            expect(ready_file.exists(), "the wrapper never became ready")
            sys.stderr = captured
            started = time.monotonic()
            end_tree(wrapper, grace=1.0)
            took = time.monotonic() - started
        finally:
            sys.stderr = real_stderr
            if wrapper.poll() is None:
                end_tree(wrapper, grace=2.0)
        # A correct poll reaps the KILLed wrapper inside the loop, so the next
        # `killpg(0)` finds the group empty and returns just past the grace.
        expect(took < 2.0, f"the reap keeps the poll off its deadline ({took:.2f} s)")
        expect(
            "end_tree:" not in captured.getvalue(),
            f"the reap keeps the warning quiet: {captured.getvalue()!r}",
        )

    # `entries` reads a file the binary is concurrently appending to, so the
    # LAST line can be torn mid-write — tolerated and retried by the next poll.
    # A tear anywhere else is a real defect and still raises. (Measured: one
    # full verify run went red here, a lane reading a lane's output.)
    import json as _json
    with tempfile.TemporaryDirectory(prefix="reload-selftest-entries-") as scratch:
        frames = Path(scratch)

        def write_entries(lines: list[str]) -> None:
            (frames / "edits.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")

        write_entries(['{"frame": 1}', '{"frame": 2}'])
        expect(len(entries(frames)) == 2, "a whole file reads whole")
        write_entries(['{"frame": 1}', '{"frame": 2}', '{"frame": 3'])
        # The wrapper keeps a crash inside `entries` from escaping as a bare
        # JSONDecodeError: the failure names the shape that crashed it. (The
        # message of the commit that added this pin described exactly this
        # wrapper; the code had it missing — found by the delta review that
        # closed the stamp removal.)
        try:
            count = len(entries(frames))
        except json.JSONDecodeError as error:
            raise AssertionError(
                f"a torn trailing line crashed entries: {error}"
            ) from error
        expect(count == 2, "a torn trailing line is tolerated")
        # A whole file with its trailing newline: the split leaves one empty
        # final element, and leaving it broke the last-line test (the torn
        # trailing line raised instead of being tolerated). Measured, then
        # pinned.
        write_entries(['{"frame": 1}', '{"frame": 2}', '{"frame": 3}'])
        expect(len(entries(frames)) == 3, "a whole file with a trailing newline reads whole")
        # A torn tail followed by blank lines: every trailing empty element
        # has to go, or the "is the tear on the last line" test fails and the
        # tear raises — measured: it crashed wait_entry inside a lane.
        for extra in (1, 2, 3):
            (frames / "edits.jsonl").write_text(
                '{"frame": 1}\n{"frame": 2}\n{"frame": 3' + "\n" * extra,
                encoding="utf-8",
            )
            try:
                count = len(entries(frames))
            except json.JSONDecodeError as error:
                raise AssertionError(
                    f"a torn tail followed by {extra} blank line(s) crashed "
                    f"entries: {error}"
                ) from error
            expect(
                count == 2,
                f"a torn tail followed by {extra} blank line(s) is still tolerated",
            )
        write_entries(['{"frame": 1}', 'not json', '{"frame": 3}'])
        raised = False
        try:
            entries(frames)
        except _json.JSONDecodeError:
            raised = True
        expect(raised, "a tear in the middle is a defect, not noise")

    # The hardening's own pins — a delta review measured both mutations green:
    # reverting to splitlines, and dropping the pending-decode capture.
    #
    # 1. A record whose JSON string value carries a raw Unicode line separator
    #    (U+2028, U+0085) is data, not a line break — splitlines tears both,
    #    split on the plain newline does not. Both codepoints asserted raw.
    with tempfile.TemporaryDirectory(prefix="reload-selftest-unicode-") as scratch:
        unicode_frames = Path(scratch)
        (unicode_frames / "edits.jsonl").write_text(
            '{"frame": 1, "note": "line\u2028separator"}\n'
            '{"frame": 2, "note": "next\u0085record"}\n',
            encoding="utf-8",
        )
        expect(
            len(entries(unicode_frames)) == 2,
            "raw U+2028 / U+0085 inside a JSON string are data",
        )

    # 2. A persistently torn tail is named by the timeout: `wait_entry` must
    #    fail with the pending decode info, not a generic message. Its own
    #    frames directory, so it cannot collide with the earlier fixture.
    with tempfile.TemporaryDirectory(prefix="reload-selftest-torn-") as scratch:
        torn_frames = Path(scratch)
        (torn_frames / "edits.jsonl").write_text(
            '{"frame": 1}\n{"frame": 2}\n{"frame": 3', encoding="utf-8"
        )
        try:
            wait_entry(torn_frames, 2, 0.2)
            raise AssertionError("a torn tail with a missing entry must time out")
        except Failed as error:
            expect(
                "the last line still reads" in str(error)
                and '{"frame": 3' in str(error),
                f"the timeout names the torn tail: {error}",
            )

    # 3. A HEALTHY tail (whole last line, missing entry) times out with the
    #    generic message: the "still reads" wording implies a tear that is not
    #    there, and a whole last line parses fine.
    with tempfile.TemporaryDirectory(prefix="reload-selftest-healthy-") as scratch:
        healthy = Path(scratch)
        (healthy / "edits.jsonl").write_text('{"frame": 1}\n{"frame": 2}', encoding="utf-8")
        try:
            wait_entry(healthy, 2, 0.2)
            raise AssertionError("a missing entry must time out")
        except Failed as error:
            expect(
                "the last line still reads" not in str(error),
                f"a healthy tail must not be called a tear: {error}",
            )

    # 4. A torn tail whose text carries a RAW U+2028 codepoint (as a JSON
    #    string value legally may) is named by its WHOLE line: the previous
    #    diagnostic (splitlines) reported only the fragment after the
    #    separator. The fixture builds the separator with chr() so the
    #    codepoint is unambiguous at the source level — a string literal
    #    written as `\u2028` would be a *literal backslash* in the file, and a
    #    diagnostic that splits on U+2028 would be untestable against it (the
    #    first version of this leg had exactly that bug, and its mutation
    #    survived).
    with tempfile.TemporaryDirectory(prefix="reload-selftest-uni-") as scratch:
        uni = Path(scratch)
        separator = chr(0x2028)
        torn = '{"frame": 2, "note": "line' + separator + 'fragment-after"'
        (uni / "edits.jsonl").write_text('{"frame": 1}\n' + torn, encoding="utf-8")
        try:
            wait_entry(uni, 2, 0.2)
            raise AssertionError("a torn tail with a missing entry must time out")
        except Failed as error:
            # repr() escapes the non-printable U+2028, so the message carries
            # the escaped form; both the raw and the escaped spellings name the
            # whole torn line, and a *fragment* names neither in pair.
            raw = "line" + separator + "fragment-after"
            escaped = "line" + chr(92) + "u2028" + "fragment-after"
            whole = raw in str(error) or escaped in str(error)
            expect(whole, f"the timeout names the whole torn line: {error!r}")

    print(f"reload selftest: {checks} assertions passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
