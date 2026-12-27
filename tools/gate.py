#!/usr/bin/env python3
"""gate.py — the fast gate, with proof it ran on the tree it claims.

The gate is `cargo fmt --check` → clippy → test → cargo-deny → every tool's
selftest. Running it by hand left two holes (R11): the log did not say which
SHA it ran against, and when the delta touched only Python, cargo reused the
previous binaries (0 `Compiling` lines) so nothing in the log tied the Rust
results to the tree under review. Both are cheap to close:

    python3 tools/gate.py --log <dir>/midori-<sha>-gate.log

writes, before anything else, the HEAD sha, the porcelain status, and the
newest mtime among *all* tracked files (R12: scanning only .rs/.wesl/.toml
left a Python-only delta invisible — exactly the case where cargo reuses its
binaries); then the gate; then a tail that repeats the sha and the verdict.
A log that says `Finished` without `Compiling` is fine when no Rust changed —
the header proves which tree that was, and the newest-file line shows whether
anything at all moved.

The log's directory is yours to choose — nothing reads it back — while the build
trees are MIDORI_CARGO_BIN (cargo's bin directory), MIDORI_CARGO_HOME (a
dedicated cargo home) and MIDORI_TARGET (the shared target directory), whose
defaults are the ones on the development host.

Exit codes: 0 green / 1 red (EXIT_FAILED) / 2 the environment could not run the gate.
"""

from __future__ import annotations

import argparse
import io
import os
import re
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# The build trees the gate runs cargo with: its bin directory goes on PATH, it
# gets a dedicated cargo home, and its target directory is the shared one unless
# the caller sets CARGO_TARGET_DIR. These are the development host's; set
# MIDORI_CARGO_BIN, MIDORI_CARGO_HOME and MIDORI_TARGET to gate another host.
CARGO = os.environ.get("MIDORI_CARGO_BIN", "/mnt/work/runner-shared/cargo-home/bin")
HOME = os.environ.get("MIDORI_CARGO_HOME", "/mnt/work/cargo-midori")
TARGET = os.environ.get("MIDORI_TARGET", "/mnt/work/target-midori")
TOOLS = [
    "check_still", "board", "evidence", "still", "mcp_session", "mcp_shot", "av_sync",
    "reload", "profile", "cas", "determinism", "chest_scene", "film", "editor",
    "particles", "compute", "verify", "make_glb", "make_lit_glb", "three_examples",
    "capture_resize", "resize_lane", "capture_cubes", "export_cubes_glb", "lambert_probe",
    "one_material_glb", "scenes_validate", "lines_probe", "decay_probe", "offscreen_probe", "capability_scan", "skybox_probe", "glb_external_texture", "envmap_probe", "clipping_probe",
    "parity_report", "parity_corpus", "perf_probe",
    # The engine-free crates must build on wasm32-wasip2 with a clean closure;
    # this is what keeps the browser-side renderer possible.
    "wasip2_closure",
    # The browser probe: its verdicts are checked without a browser, so one whose
    # light threshold or loop check stopped discriminating is caught here.
    "web_probe",
    "gate",
]

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_ENV = 2


class NoProvenance(RuntimeError):
    """The tree cannot be identified, so no log may claim to describe it.

    Deliberately not an OSError: `EnvironmentError` is an alias of OSError
    on Python 3, and catching it swallowed every OSError the gate body raised
    (a missing tool script, a full disk) into a clean `EXIT_ENV` — a red
    gate reported as "wrong environment" (R13). Only this class is caught.
    """



def environment() -> dict[str, str]:
    env = dict(os.environ)
    env["PATH"] = CARGO + os.pathsep + env.get("PATH", "")
    env["CARGO_HOME"] = HOME
    # An explicit CARGO_TARGET_DIR from the caller wins. Forcing TARGET here
    # meant a gate run from a /tmp copy silently wrote that copy's binaries
    # (CARGO_MANIFEST_DIR baked to the copy) into the shared cache — the
    # exact poisoning the AGENTS entry warns about, committed by the tool
    # that was meant to prevent it.
    env.setdefault("CARGO_TARGET_DIR", TARGET)
    env["CARGO_NET_OFFLINE"] = "true"
    return env


def git(*args: str) -> str:
    done = subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True, check=False)
    if done.returncode != 0:
        raise NoProvenance(f"git {' '.join(args)} in {ROOT}: {done.stderr.strip()}")
    return done.stdout.strip()


def header(out) -> None:
    sha = git("rev-parse", "HEAD")
    porcelain = git("status", "--porcelain")
    out.write(f"gate: sha {sha}\n")
    state = "clean" if not porcelain else "DIRTY:" + os.linesep + porcelain
    out.write(f"gate: porcelain {state}\n")
    newest = 0.0
    newest_path = ""
    for line in git("ls-files").splitlines():
        path = ROOT / line
        if path.is_file():
            mtime = path.stat().st_mtime
            if mtime > newest:
                newest, newest_path = mtime, line
    stamp = time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(newest)) if newest else "none"
    out.write(f"gate: newest tracked file {newest_path or '(none)'} at {stamp}\n")
    out.write(f"gate: started {time.strftime('%Y-%m-%d %H:%M:%S')}\n")
    out.flush()


def run(out, label: str, command: list[str]) -> bool:
    out.write(f"\n$ {label}\n")
    out.flush()
    done = subprocess.run(command, cwd=ROOT, env=environment(), capture_output=True, text=True)
    out.write(done.stdout)
    if done.stderr:
        out.write(done.stderr)
    out.write(f"[{label}] exit {done.returncode}\n")
    out.flush()
    return done.returncode == 0


def gate(out) -> bool:
    steps = [
        ("fmt --check", ["cargo", "fmt", "--all", "--", "--check"]),
        ("clippy", ["cargo", "clippy", "--workspace", "--all-targets", "--locked", "--offline", "--", "-D", "warnings"]),
        # The engine-free crates' wasm-only files are behind `cfg(target_family =
        # "wasm")` and the host line above never compiles them; a first cut of
        # midori-web shipped with seven lint errors there and this gate green.
        ("clippy --target wasm32-wasip2", ["cargo", "clippy", "--target", "wasm32-wasip2", "-p", "midori-web", "--lib", "--locked", "--offline", "--", "-D", "warnings"]),
        ("test", ["cargo", "test", "--workspace", "--locked", "--offline"]),
        ("deny", ["cargo", "deny", "check", "licenses", "bans", "sources"]),
    ]
    for label, command in steps:
        if not run(out, label, command):
            out.write(f"\ngate: RED at {label}\n")
            return False
    for tool in TOOLS:
        if not run(out, f"{tool} --selftest", [sys.executable, f"tools/{tool}.py", "--selftest"]):
            out.write(f"\ngate: RED at {tool} --selftest\n")
            return False
    # The generated status must match its sources: a hand-edit or a forgotten
    # regeneration is exactly the staleness that made the old hand-written
    # status claim 1 of 588 examples while 42 boards had landed.
    if not run(out, "parity_report --check", [sys.executable, "tools/parity_report.py", "--check"]):
        out.write("\ngate: RED at parity_report --check\n")
        return False
    return True


def tail(out, ok: bool) -> None:
    out.write(f"\ngate: finished {time.strftime('%Y-%m-%d %H:%M:%S')}\n")
    out.write(f"gate: sha {git('rev-parse', 'HEAD')}\n")
    out.write(f"gate: {'GREEN' if ok else 'RED'}\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("--log", type=Path, help="where the full log goes (required unless --selftest)")
    parser.add_argument("--selftest", action="store_true")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    if arguments.log is None:
        parser.error("--log is required")
    if not Path(HOME).is_dir() or not Path(TARGET).is_dir() or not Path(CARGO).is_dir():
        print("gate: cargo home, target dir or cargo bin missing — set MIDORI_CARGO_HOME, "
              "MIDORI_TARGET and MIDORI_CARGO_BIN", file=sys.stderr)
        return EXIT_ENV
    # Prove the tree before touching the log: a header that is not a sha
    # makes the log worthless as evidence, and opening the file first would
    # leave an empty one behind on a tree that has no sha at all (R13).
    try:
        provenance = io.StringIO()
        header(provenance)
    except NoProvenance as error:
        print(f"gate: {error}", file=sys.stderr)
        return EXIT_ENV
    # Write beside the target and rename at the end: a gate that dies mid-way
    # (a tool raising, a disk filling) must leave no half log that looks
    # complete but has no verdict (R14).
    arguments.log.parent.mkdir(parents=True, exist_ok=True)
    partial = arguments.log.with_name(f".{arguments.log.name}.partial-{os.getpid()}")
    try:
        with partial.open("w", encoding="utf-8") as out:
            out.write(provenance.getvalue())
            ok = gate(out)
            tail(out, ok)
        partial.replace(arguments.log)
    finally:
        if partial.exists():
            partial.unlink()
    # Echo the log's tail for the caller; a log that is somehow not there
    # is reported, not crashed on (R19: the read raised FileNotFoundError
    # and that traceback, not the missing log, was what the user saw).
    # The else branch has no assertion by decision (R20): reaching it needs
    # main() to finish with the log missing, which only a patched
    # Path.replace can arrange; both branches print to stderr and the return
    # value comes from `ok` alone. Keep complaint-variable names out of this
    # comment — verify.py's tool audit reads them here in main()'s body.
    if arguments.log.is_file():
        print(arguments.log.read_text(encoding="utf-8")[-1500:], file=sys.stderr)
    else:
        print(f"gate: {arguments.log} was not written", file=sys.stderr)
    if not ok:
        return EXIT_FAILED
    return EXIT_OK


def selftest() -> int:
    checks = 0

    # The three directories `main` insists on before it proves the tree. They
    # are real trees on a working host and routinely deleted by housekeeping
    # (`rm -rf target-<name>` between slices), so a selftest that read the
    # caller's values would go red on a perfectly good checkout — measured:
    # MIDORI_TARGET pointing at a target that had just been cleaned failed the
    # OSError step with "cargo home, target dir or cargo bin missing".
    import tempfile as _tempfile

    _scratch = _tempfile.TemporaryDirectory(prefix="gate-selftest-dirs-")
    _module = sys.modules[__name__]
    _saved_dirs = (_module.HOME, _module.TARGET, _module.CARGO)
    _module.HOME = _module.TARGET = _module.CARGO = _scratch.name

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    import contextlib
    import io
    import subprocess
    import tempfile

    @contextlib.contextmanager
    def throwaway_git_tree(commit: bool = True):
        """ROOT pointed at a fresh git tree, so calls that need a sha work
        even when --selftest runs on a bare export with no .git of its own."""
        gate_module = sys.modules[__name__]
        original_root = gate_module.ROOT
        with tempfile.TemporaryDirectory(prefix="gate-selftest-tree-") as scratch:
            subprocess.run(["git", "init", "-q", scratch], check=True)
            (Path(scratch) / "f.py").write_text("x = 1\n", encoding="utf-8")
            if commit:
                subprocess.run(["git", "-C", scratch, "add", "f.py"], check=True)
                # --no-verify: the workspace installs commit hooks that
                # inspect the repository by path; this is a throwaway tree.
                subprocess.run(["git", "-C", scratch, "-c", "user.email=x@x", "-c", "user.name=x", "commit", "-qm", "c", "--no-verify"], check=True)
            gate_module.ROOT = Path(scratch)
            try:
                yield Path(scratch)
            finally:
                gate_module.ROOT = original_root

    # The module as a script is `__main__`; patching it is how the stubs
    # below reach `run`, `TOOLS` and `ROOT` without threading them through.
    gate_module = sys.modules[__name__]

    # The header names the sha and says whether the tree is clean; a dirty
    # tree is reported, never hidden. Driven on a throwaway git tree, not on
    # ROOT: --selftest must pass on a bare export with no .git of its own.
    with throwaway_git_tree() as scratch:
        buffer = io.StringIO()
        header(buffer)
        text = buffer.getvalue()
    expect(text.startswith("gate: sha ") and len(text.splitlines()[0]) == len("gate: sha ") + 40, "the first line is the 40-char sha")
    expect("gate: porcelain clean" in text, "a clean tree is recorded clean")
    # And a dirty one is recorded dirty: a header that always says clean is a
    # log that vouches for a tree it never looked at (R15: that mutation
    # survived since R12).
    with throwaway_git_tree() as dirty:
        (dirty / "g.py").write_text("y = 2\n", encoding="utf-8")
        buffer = io.StringIO()
        header(buffer)
        dirty_text = buffer.getvalue()
    expect("gate: porcelain DIRTY:" in dirty_text, "a dirty tree is recorded dirty")
    expect("g.py" in dirty_text, "and names the file")
    expect("gate: newest tracked file f.py" in text, "the newest tracked file is named")
    expect(" at 1970-01-01" not in text, "and it is a real file, not the epoch")
    # And it is the newest of *all* tracked files, not the newest Rust one:
    # a Python file touched after the Rust one must win (R16: restricting the
    # scan to .rs/.wesl/.toml — the R11 bug — left this green).
    with throwaway_git_tree() as mixed:
        later = mixed / "later.py"
        later.write_text("z = 3\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(mixed), "add", "later.py"], check=True)
        subprocess.run(["git", "-C", str(mixed), "-c", "user.email=x@x", "-c", "user.name=x", "commit", "-qm", "later", "--no-verify"], check=True)
        os.utime(later, (time.time() + 5, time.time() + 5))
        buffer = io.StringIO()
        header(buffer)
        mixed_text = buffer.getvalue()
    expect("gate: newest tracked file later.py" in mixed_text, "a Python file newer than the Rust one is the newest")
    # A step that fails is reported as a failing step, and the gate goes red.
    buffer = io.StringIO()
    expect(not run(buffer, "false", ["false"]), "a failing command is a failing step")
    expect("[false] exit 1" in buffer.getvalue(), "and its exit code is written")
    buffer = io.StringIO()
    expect(run(buffer, "true", ["true"]), "a passing command is a passing step")
    # main() is where R13's swallow lived, and no function-level assertion
    # could see it. Drive main() itself: on a tree with no sha it returns
    # EXIT_ENV and leaves no file; a tool that raises propagates rather than
    # turning into EXIT_ENV.
    # And only NoProvenance is caught: an OSError out of header() (a git we
    # cannot execute, an unreadable tree) is a broken environment to report
    # as a crash, never as a clean EXIT_ENV — R15: widening the except to
    # (NoProvenance, OSError) survived every assertion above.
    with throwaway_git_tree() as scratch:
        # No git on PATH: subprocess.run itself raises FileNotFoundError, an
        # OSError from inside header(). Drive main(), not header(): EXIT_ENV
        # is main()'s return, and a probe that only calls header() cannot
        # see whether the widened except turned this into a clean exit
        # (R16: deleting the source scan below left that probe green).
        saved_path = os.environ.get("PATH")
        os.environ["PATH"] = ""
        try:
            said = io.StringIO()
            with contextlib.redirect_stderr(said):
                try:
                    main(["--log", str(scratch / "out" / "log.txt")])
                    escaped = False
                except OSError:
                    escaped = True
        finally:
            if saved_path is None:
                os.environ.pop("PATH", None)
            else:
                os.environ["PATH"] = saved_path
        expect(escaped, "an OSError out of header() escapes main(), it is not EXIT_ENV")
    # The except clause itself: NoProvenance alone, never widened to OSError.
    source = Path(__file__).read_text(encoding="utf-8")
    # every `except … as error:` in the file, parenthesised or not
    excepts = re.findall(r"^\s*except ([^:]+?) as error:", source, re.M)
    expect(
        excepts == ["NoProvenance"],
        f"the one `except … as error` is NoProvenance alone, found {excepts}",
    )
    # A git tree with no commit has no HEAD: that shape must refuse too.
    with throwaway_git_tree(commit=False) as scratch:
        target = scratch / "out" / "log.txt"
        said = io.StringIO()
        with contextlib.redirect_stderr(said):
            outcome = main(["--log", str(target)])
        expect(outcome == EXIT_ENV, "a tree with no sha is EXIT_ENV from main()")
        expect(not target.exists(), "and main() leaves no log behind")
        expect("gate: git" in said.getvalue(), "and says why on stderr")
    with tempfile.TemporaryDirectory(prefix="gate-selftest-raise-") as scratch:
        (Path(scratch) / "broken.py").write_text("import sys\nsys.exit(3)\n", encoding="utf-8")
        original_tools, original_run = TOOLS[:], run
        try:
            def raising_step(out, label, command):
                if label in ("fmt --check", "clippy", "clippy --target wasm32-wasip2", "test", "deny"):
                    out.write(f"\n$ {label}\n(stubbed)\n[{label}] exit 0\n")
                    return True
                raise FileNotFoundError(f"tools/{command[1]}: gone")
            TOOLS[:] = ["broken"]
            gate_module.run = raising_step
            buffer = io.StringIO()
            try:
                gate(buffer)
                raised = False
            except FileNotFoundError:
                raised = True
            expect(raised, "a tool that raises propagates out of gate(), not swallowed into a verdict")
        finally:
            TOOLS[:] = original_tools
            gate_module.run = original_run
    # A gate that dies mid-way (a tool raising) must leave no complete-looking
    # log behind: main() writes beside the target and renames only on success.
    with throwaway_git_tree() as scratch:
        target = scratch / "out" / "log.txt"
        original_tools, original_run = TOOLS[:], run
        try:
            def raise_in_tool(out, label, command):
                if label in ("fmt --check", "clippy", "clippy --target wasm32-wasip2", "test", "deny"):
                    out.write(f"\n$ {label}\n(stubbed)\n[{label}] exit 0\n")
                    return True
                raise RuntimeError("tool died")
            TOOLS[:] = ["broken"]
            gate_module.run = raise_in_tool
            try:
                main(["--log", str(target)])
                died = False
            except RuntimeError:
                died = True
            expect(died, "a tool that dies propagates out of main()")
            expect(not target.exists(), "and no log is left at the target")
            expect(not list(target.parent.glob(".log.txt.partial-*")), "and no partial either")
        finally:
            TOOLS[:] = original_tools
            gate_module.run = original_run
    # And the log actually lands at the target with its verdict last. This is
    # a behaviour assertion on purpose: a source scan for the publish line
    # was self-certifying — the assertion's own literal was inside the text
    # it scanned, so deleting the real `replace` left it green (R17). Cargo
    # steps are stubbed so main() runs to the end without building.
    def drive_main(steps):
        """main() on a throwaway tree with the cargo steps stubbed by `steps`;
        returns (outcome, log text or None). TOOLS and run are restored."""
        with throwaway_git_tree() as scratch:
            target = scratch / "out" / "log.txt"
            original_run, original_tools = run, TOOLS[:]
            try:
                gate_module.run = steps
                gate_module.TOOLS[:] = []
                with contextlib.redirect_stderr(io.StringIO()):
                    outcome = main(["--log", str(target)])
                text = target.read_text(encoding="utf-8") if target.is_file() else None
                partials = list(target.parent.glob(".log.txt.partial-*"))
            finally:
                gate_module.run, TOOLS[:] = original_run, original_tools
            return outcome, text, partials

    def stub(verdicts: dict[str, bool]):
        def step(out, label, command):
            ok = verdicts.get(label, True)
            out.write(f"\n$ {label}\n(stubbed {'ok' if ok else 'fail'})\n[{label}] exit {0 if ok else 1}\n")
            return ok
        return step

    # The tool list is whatever the justfile registers, not a number to keep
    # in step by hand: a 21st tool broke a hard-coded 20 here.
    justfile = (ROOT / "justfile").read_text(encoding="utf-8")
    # The class admits digits: `wasip2_closure` is a tool, and a number in a
    # name is not a reason to undercount what the justfile registers.
    registered = len(re.findall(r"^\s*python3 tools/[a-z0-9_]+\.py --selftest\s*$", justfile, re.M))
    tools_before = TOOLS[:]
    outcome, written, partials = drive_main(stub({}))
    expect(TOOLS == tools_before, "drive_main gives the tool list back")
    expect(len(TOOLS) == registered, f"the gate runs every tool the justfile registers ({len(TOOLS)} vs {registered})")
    expect(outcome == EXIT_OK, "a green gate exits 0 from main()")
    expect(written is not None, "and the log is at the target")
    expect(written.startswith("gate: sha "), "and it begins with the provenance header")
    expect(written.rstrip().endswith("gate: GREEN"), "and ends with the verdict")
    expect("gate: RED" not in written, "with no red verdict in it")
    expect(partials == [], "and no partial left beside it")
    # The red path, driven end to end: a failing step must reach the log as
    # the verdict, not only as a step line. R18: `main()` passing a constant
    # True to tail() survived every green-path drive above — a red gate could
    # write `gate: RED at fmt --check` and then `gate: GREEN`.
    outcome, written, partials = drive_main(stub({"deny": False}))
    expect(outcome == EXIT_FAILED, "a red gate exits 1 from main()")
    expect(written is not None, "and still lands its log")
    expect("RED at deny" in written, "naming the failing step")
    expect(written.rstrip().endswith("gate: RED"), "and ends with RED, whatever the steps above said")
    expect(partials == [], "and no partial left beside it either")
    # The publish is a rename, not a copy of the partial over the target: a
    # copy leaves the half log behind if killed between the two (R16). The
    # literal is split so this assertion's own text is not what it finds.
    source = Path(__file__).read_text(encoding="utf-8")
    code = re.sub(r"^\s*#.*$", "", source, flags=re.M)
    expect("partial." + "replace(arguments.log)" in code, "the log is published by rename")
    expect(re.search(r"arguments\.log\.write_bytes\(", code) is None, "not by writing the target from the partial")
    # The caller's target directory is respected, never overridden (a forced
    # one wrote /tmp-copy binaries into the shared cache: R13 follow-up).
    saved = os.environ.get("CARGO_TARGET_DIR")
    try:
        os.environ["CARGO_TARGET_DIR"] = "/tmp/elsewhere-target"
        expect(environment()["CARGO_TARGET_DIR"] == "/tmp/elsewhere-target", "a caller's CARGO_TARGET_DIR wins")
        del os.environ["CARGO_TARGET_DIR"]
        expect(environment()["CARGO_TARGET_DIR"] == TARGET, "without one, the shared target is the default")
    finally:
        if saved is None:
            os.environ.pop("CARGO_TARGET_DIR", None)
        else:
            os.environ["CARGO_TARGET_DIR"] = saved
    # The tail repeats the sha and the verdict.
    with throwaway_git_tree():
        buffer = io.StringIO()
        tail(buffer, True)
        expect(buffer.getvalue().rstrip().endswith("gate: GREEN"), "a green run's tail ends GREEN")
        expect("gate: sha " in buffer.getvalue(), "and repeats the sha")
    # The red branch must say RED, not just "not GREEN": a tail that prints
    # GREEN whatever happened is a self-authenticating artifact lying about
    # itself (R12 measured exactly that mutation surviving).
    # And the gate itself must go red when one of its tools fails. The real
    # steps are stubbed here — the point is the dispatch: a failing tool
    # selftest must reach `return False`, not be logged and stepped over
    # (R12: that mutation left --selftest at 8/8).
    import tempfile
    with tempfile.TemporaryDirectory(prefix="gate-selftest-") as scratch:
        broken = Path(scratch) / "broken.py"
        broken.write_text("import sys\nprint('nope', file=sys.stderr)\nsys.exit(3)\n", encoding="utf-8")
        buffer = io.StringIO()
        original_tools, original_root = TOOLS[:], ROOT
        # A failing *cargo* step must turn the gate red, whichever step it
        # is and whatever else is in the list (R13: dropping the step's
        # `return False`, or deleting a step, left the selftest green; R14:
        # pinning the stub to `deny` only caught it when `deny` happened to
        # be the one deleted). Every step fails here, the assertion is on the
        # first, and a real tool sits in the list so "stopped before the tool
        # loop" is a claim the log can contradict.
        buffer = io.StringIO()
        original_run = run
        original_tools = TOOLS[:]
        try:
            def failing_step(out, label, command):
                out.write(f"\n$ {label}\n(simulated failure)\n[{label}] exit 1\n")
                return False
            gate_module = sys.modules[__name__]
            gate_module.run = failing_step
            TOOLS[:] = ["broken"]
            expect(not gate(buffer), "a failing cargo step turns the gate red")
            expect("RED at fmt --check" in buffer.getvalue(), "and names the first step, which is where it stopped")
            expect("broken --selftest" not in buffer.getvalue(), "and stops before the tool loop")
        finally:
            TOOLS[:] = original_tools
            gate_module.run = original_run
        # And the step list itself is pinned: with only `deny` failing, the
        # gate must stop there and name it. Delete the deny step and nothing
        # is red — which is exactly the mutation this catches (R14: the
        # all-steps-fail stub above walks past a missing deny).
        buffer = io.StringIO()
        try:
            def only_deny_fails(out, label, command):
                if label == "deny":
                    out.write(f"\n$ {label}\n(simulated failure)\n[{label}] exit 1\n")
                    return False
                out.write(f"\n$ {label}\n(stubbed)\n[{label}] exit 0\n")
                return True
            gate_module.run = only_deny_fails
            TOOLS[:] = ["broken"]
            expect(not gate(buffer), "a deny step that fails turns the gate red")
            expect("RED at deny" in buffer.getvalue(), "and names deny, so the step exists")
            expect("broken --selftest" not in buffer.getvalue(), "and stops before the tool loop")
        finally:
            TOOLS[:] = original_tools
            gate_module.run = original_run
        try:
            TOOLS[:] = ["broken"]
            gate_module = sys.modules[__name__]
            gate_module.ROOT = Path(scratch)
            # Cargo steps are stubbed by pointing the gate at a `true` command.
            original_run = run
            def stub(out, label, command):
                if label in ("fmt --check", "clippy", "clippy --target wasm32-wasip2", "test", "deny"):
                    out.write(f"\n$ {label}\n(stubbed)\n[{label}] exit 0\n")
                    return True
                return original_run(out, label, command)
            gate_module.run = stub
            expect(not gate(buffer), "a failing tool selftest turns the gate red")
            expect("RED at broken --selftest" in buffer.getvalue(), "and names the tool")
        finally:
            TOOLS[:] = original_tools
            gate_module.ROOT = original_root
            gate_module.run = original_run
    with throwaway_git_tree():
        buffer = io.StringIO()
        tail(buffer, False)
        expect(buffer.getvalue().rstrip().endswith("gate: RED"), "a red run's tail ends RED")
    _module.HOME, _module.TARGET, _module.CARGO = _saved_dirs
    _scratch.cleanup()
    print(f"gate selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
