#!/usr/bin/env python3
"""Load the packaged midori component in a real browser and read what it drew.

This is the pixel half of W3a: a unit test cannot see a pixel, and the whole
claim of `midori-web` is that a scene document reaches a WebGL 2 context
through the component model. The probe navigates shirabe to the dist, waits
for the boot to settle, and reads two things the component publishes on its
canvas from inside its own draw: the centre pixel it just read back, and a
frame counter. A page-side readPixels cannot do it: the drawing buffer is not
preserved, and every read from another task came back [0, 0, 0, 0] (measured).
Background #0b1020 is about (1, 1, 4) on the canvas; a lit cube is well above
that, and a loop that runs puts the counter up while the probe watches.

Usage: python3 tools/web_probe.py --dist <dist dir> [--port 0]
       python3 tools/web_probe.py --selftest
Exit codes: 0 the cube is on the canvas and the loop runs, 1 not, 2 could not run.
"""
from __future__ import annotations

import argparse
import http.server
import json
import os
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

EXIT_OK, EXIT_FAILED, EXIT_ENV = 0, 1, 2

# The light level a lit cube reaches. Background #0b1020 is about (1, 1, 4) on
# the canvas, so the sum is 6; a cube centre is far above it either way.
LIT_SUM = 60


def verdict_probe(last):
    """The page answer as (exit code, one line for stderr).

    Split from the browser run so the decision itself can be tested without a
    browser: a probe whose verdict cannot fail guards nothing, and its own
    negative controls have to be checkable.
    """
    if not last or not last.get("canvas") or not last.get("gl"):
        return EXIT_FAILED, "no webgl2 canvas on the page"
    lines = []
    if last.get("error"):
        lines.append("the component reported: " + str(last["error"]))
    published = last.get("published") or []
    if len(published) != 3:
        # Keep whatever the error line said: a scene that failed to load is the
        # usual reason a pixel went missing, and the message is the diagnosis.
        lines.append("the component published no centre pixel")
        return EXIT_FAILED, chr(10).join(lines)
    lit = sum(published) > LIT_SUM
    verdict = "LIT" if lit else "dark"
    lines.append(f"published centre {published}: {verdict}")
    return (EXIT_OK if lit else EXIT_FAILED), chr(10).join(lines)


def verdict_loop(before, after):
    """The frame counter has to advance while the probe watches."""
    return (EXIT_OK if after > before else EXIT_FAILED), f"frames: {before} -> {after}"


def verdict_track(count, before, after):
    """The track has to reach a curve, not just run a clock.

    `verdict_clock` proves the clock advances; routing `position_at` back to
    `None` — the bug this slice replaced — leaves the clock advancing and the
    frames counting. This compares what a track actually read at two samples.

    `count` is how many tracks the document carries. Without it an empty
    reading is ambiguous: it is the right answer for a still scene and the
    wrong one for a scene whose tracks answered nothing (the adversarial seat
    measured that the first cut called the broken case green).
    """
    if count == 0:
        return EXIT_OK, "track: none (the scene carries no anim.track)"
    if not before or not after:
        return EXIT_FAILED, f"track: {count} in the document but none read ({before} -> {after})"
    if before != after:
        return EXIT_OK, f"track: {before} -> {after}"
    return EXIT_FAILED, f"track did not move: {before} -> {after}"

def verdict_clock(before, after):
    """The scene clock has to be a clock.

    A number that never moves is a track read at 0 forever — the bug W3b
    replaced. The frame counter advances either way, so it cannot stand in for
    this. Split out like the other verdicts so it can be checked without a
    browser.
    """
    if after > before:
        return EXIT_OK, f"clock: {before:.3f} -> {after:.3f}"
    return EXIT_FAILED, f"clock did not advance: {before} -> {after}"

def selftest() -> int:
    """The verdict negative controls, without a browser."""
    green = {"canvas": True, "gl": True, "published": [148, 148, 148], "frames": 6}
    cases = [
        ("a lit cube on a canvas", green, EXIT_OK),
        # These two carry a valid three-value `published` on purpose: without it
        # the `len(published) != 3` branch below fails the case too, and deleting
        # the canvas/gl guard would stay green (the adversarial seat measured
        # exactly that). With it, only the guard can make them fail.
        # A three-value `published` on purpose: without it the `len(published)
        # != 3` branch fails the case too, and deleting the canvas/gl guard
        # would stay green (the adversarial seat measured that). The two
        # clauses stay redundant for a `canvas: False` answer — a page with no
        # canvas has no `gl` either — which the real probe cannot tell apart
        # and does not need to.
        ("no canvas", {"canvas": False, "published": [148, 148, 148]}, EXIT_FAILED),
        ("a canvas without webgl2", {"canvas": True, "gl": False, "published": [148, 148, 148]}, EXIT_FAILED),
        ("a dark centre", dict(green, published=[1, 1, 4]), EXIT_FAILED),
        ("a centre just above the background", dict(green, published=[20, 20, 20]), EXIT_FAILED),
        ("no published pixel", dict(green, published=[]), EXIT_FAILED),
        ("a short pixel", dict(green, published=[148, 148]), EXIT_FAILED),
        ("an error is reported but the cube is lit", dict(green, error="stale"), EXIT_OK),
        # A missing pixel with an error attached: the reason has to survive
        # the branch, pinned so a rewrite cannot drop it.
        ("no pixel but an error to explain it", dict(green, published=[], error="fetch failed"), EXIT_FAILED),
    ]
    for name, last, want in cases:
        got, line = verdict_probe(last)
        if got != want:
            print(f"selftest: {name}: wanted {want}, got {got} ({line})", file=sys.stderr)
            return EXIT_ENV
        # The guard says which guard: a rewritten message that stops saying
        # "webgl2 canvas" would pass a test that only looks at the exit code.
        if name.startswith(("no canvas", "a canvas without webgl2")):
            if "webgl2 canvas" not in line:
                print(f"selftest: {name}: the guard stopped naming itself ({line})", file=sys.stderr)
                return EXIT_ENV
        if want == EXIT_FAILED and not line.strip():
            print(f"selftest: {name}: failed without a reason", file=sys.stderr)
            return EXIT_ENV
        # A failure that carries a built error line must keep it. The branch
        # already did; the case below makes that a contract instead of a habit,
        # so a rewrite of the message cannot quietly lose the reason.
        if want == EXIT_FAILED and last.get("error") and last["error"] not in line:
            print(f"selftest: {name}: dropped the error line", file=sys.stderr)
            return EXIT_ENV
    loops = [(6, 21, EXIT_OK), (6, 6, EXIT_FAILED), (9, 8, EXIT_FAILED)]
    for before, after, want in loops:
        got, line = verdict_loop(before, after)
        if got != want:
            print(f"selftest: loop {before}->{after}: wanted {want}, got {got} ({line})", file=sys.stderr)
            return EXIT_ENV
    clocks = [(0.4, 1.4, EXIT_OK), (0.4, 0.4, EXIT_FAILED), (1.4, 0.4, EXIT_FAILED)]
    for before, after, want in clocks:
        got, line = verdict_clock(before, after)
        if got != want:
            print(f"selftest: clock {before}->{after}: wanted {want}, got {got} ({line})", file=sys.stderr)
            return EXIT_ENV
    # Counted from the lists, not spelled out: emptying a case list while the
    # number stayed put would report a check it did not make (the seam seat
    # measured `+ 6` still printing 15 with the clock cases gone).
    tracks = [
        (0, [], [], EXIT_OK),  # a still scene: no track, nothing to read
        (1, [0.0, 1.0, 0.0], [0.5, 1.0, 0.0], EXIT_OK),
        (1, [0.0, 1.0, 0.0], [0.0, 1.0, 0.0], EXIT_FAILED),
        # One track in the document and nothing read: the bug this replaces.
        (1, [], [], EXIT_FAILED),
        (1, [], [0.5, 1.0, 0.0], EXIT_FAILED),
        (2, [], [], EXIT_FAILED),
    ]
    for count, before, after, want in tracks:
        got, line = verdict_track(count, before, after)
        if got != want:
            print(f"selftest: track count={count} {before}->{after}: wanted {want}, got {got} ({line})", file=sys.stderr)
            return EXIT_ENV
    print(f"web_probe selftest: {len(cases) + len(loops) + len(clocks) + len(tracks)} verdicts checked")
    return EXIT_OK


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def call(base: str, path: str, body=None):
    req = urllib.request.Request(
        base + path,
        method="POST" if body is not None else "GET",
        data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json"},
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(req, timeout=30) as resp:
        return json.loads(resp.read())


def wait_healthy(base: str, timeout: float) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            call(base, "/health")
            return
        except Exception:  # noqa: BLE001 - probe loop
            time.sleep(0.2)
    raise RuntimeError(f"shirabe at {base} never became healthy")


def serve(directory: str, port: int) -> http.server.ThreadingHTTPServer:
    def handler(*a, **k):  # noqa: ANN001, ANN002, ANN003
        return http.server.SimpleHTTPRequestHandler(*a, directory=directory, **k)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


# What the page answers. The canvas is the one the component made (`#midori`);
# the pixel and the frame count are what it published from inside its draw.
PROBE = r"""
(() => {
  const canvas = document.getElementById('midori');
  if (!canvas) return {canvas: false};
  const gl = canvas.getContext('webgl2');
  if (!gl) return {canvas: true, gl: false};
  const w = gl.drawingBufferWidth, h = gl.drawingBufferHeight;
  return {
    canvas: true, gl: true, w, h,
    ready: document.documentElement.getAttribute('data-tairitsu-ready') || null,
    frames: Number(canvas.getAttribute('data-frames') || 0),
    published: (canvas.getAttribute('data-center') || '').split(',').map(Number),
    // The clock the frame was built at. A scene with a track reads it into its
    // curves; a still scene carries it too, so a number that never moves is
    // either a still scene or a clock that is not wired.
    clock: Number(canvas.getAttribute('data-clock') || 0),
    // What the tracks read at that clock, if the scene has any.
    // An empty attribute means the scene has no track; `''.split(',')` is [''],
    // which `Number` turns into [0] — a track that never moves.
    track: (canvas.getAttribute('data-track') || '').split(',').filter((s) => s !== '').map(Number),
    // How many tracks the document carries: an empty `track` means 'no
    // track' only when this is 0.
    trackCount: Number(canvas.getAttribute('data-tracks') || 0),
    error: canvas.getAttribute('data-error'),
  };
})()
"""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--selftest", action="store_true", help="check the verdict without a browser")
    parser.add_argument("--dist")
    parser.add_argument("--shirabe-bin", default="shirabe")
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--timeout", type=float, default=60.0)
    # A scene with an `anim.track` slides its model, so the centre of the frame
    # is background at some instants and not at others. The clock proof is what
    # matters there; requiring a lit centre would make a moving scene look
    # broken.
    parser.add_argument(
        "--allow-dark",
        action="store_true",
        help="a tracked scene may not have its model at the centre",
    )
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if not args.dist:
        parser.error("--dist is required unless --selftest")
    if not shutil.which(args.shirabe_bin):
        print("could not run: no shirabe on PATH", file=sys.stderr)
        return EXIT_ENV
    dist = os.path.abspath(args.dist)
    if not os.path.isfile(os.path.join(dist, "index.html")):
        print(f"could not run: no index.html under {dist}", file=sys.stderr)
        return EXIT_ENV

    server = serve(dist, free_port())
    page_port = server.server_address[1]
    debug_port = args.port or free_port()
    base = f"http://127.0.0.1:{debug_port}"
    browser = subprocess.Popen(
        [args.shirabe_bin, "debug", "--port", str(debug_port)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    try:
        wait_healthy(base, 30.0)
        # `/health` is up before Chromium is; a navigate in that window answers
        # 503. Retry it for a few seconds rather than racing (measured: three
        # runs in a row died here with the server healthy).
        deadline = time.time() + 30.0
        while True:
            try:
                call(base, "/navigate", {"url": f"http://127.0.0.1:{page_port}/index.html"})
                break
            except urllib.error.HTTPError as error:
                if error.code != 503 or time.time() > deadline:
                    raise
                time.sleep(0.5)
        deadline = time.time() + args.timeout
        last = None
        while time.time() < deadline:
            last = call(base, "/evaluate", {"expression": PROBE}).get("data", {}).get("result")
            if last and last.get("canvas") and last.get("gl") and int(last.get("frames") or 0) > 5:
                break
            time.sleep(0.5)
        print(json.dumps(last))
        code, line = verdict_probe(last)
        print(line, file=sys.stderr)
        # A tracked scene may have moved its model off the centre: the clock
        # proof below is what such a run is for, and a dark centre is not a
        # failure there. Without `--allow-dark` a dark centre still fails.
        if code != EXIT_OK and not (
            args.allow_dark and last and len(last.get("published") or []) == 3
        ):
            # Spelled out: the gate audit reads for a failure return inside
            # a branch, not a variable that happens to hold one.
            return EXIT_FAILED
        # The loop proof: the counter advances while we watch.
        before = int(last.get("frames") or 0)
        time.sleep(1.0)
        after_probe = call(base, "/evaluate", {"expression": PROBE}).get("data", {}).get("result") or {}
        after = int(after_probe.get("frames") or 0)
        code, line = verdict_loop(before, after)
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
        # And the scene clock has to be a clock: a number that never moves is a
        # track read at 0 forever (the slice before this one). The frame
        # counter advances either way — it is the clock the curves read.
        clock_before = float(last.get("clock") or 0.0)
        clock_after = float(after_probe.get("clock") or 0.0)
        code, line = verdict_clock(clock_before, clock_after)
        print(line, file=sys.stderr)
        if code != EXIT_OK:
            return EXIT_FAILED
        track_before = last.get("track") or []
        track_after = after_probe.get("track") or []
        code, line = verdict_track(
            int(last.get("trackCount") or 0), track_before, track_after
        )
        print(line, file=sys.stderr)
        return EXIT_OK if code == EXIT_OK else EXIT_FAILED
    finally:
        # Reap the whole process tree: shirabe spawns Chromium, and a terminate
        # of the parent alone has left orphans behind on this host before.
        try:
            os.killpg(browser.pid, 15)
        except ProcessLookupError:
            pass
        try:
            browser.wait(timeout=10)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(browser.pid, 9)
            except ProcessLookupError:
                pass
            browser.wait()
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())