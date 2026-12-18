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
    error: canvas.getAttribute('data-error'),
  };
})()
"""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--dist", required=True)
    parser.add_argument("--shirabe-bin", default="shirabe")
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--timeout", type=float, default=60.0)
    args = parser.parse_args()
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
        if not last or not last.get("canvas") or not last.get("gl"):
            print("no webgl2 canvas on the page", file=sys.stderr)
            return EXIT_FAILED
        if last.get("error"):
            print(f"the component reported: {last['error']}", file=sys.stderr)
        published = last.get("published") or []
        if len(published) != 3:
            print("the component published no centre pixel", file=sys.stderr)
            return EXIT_FAILED
        lit = sum(published) > 60
        print(f"published centre {published}: {'LIT' if lit else 'dark'}", file=sys.stderr)
        if not lit:
            return EXIT_FAILED
        # The loop proof: the counter advances while we watch.
        before = int(last.get("frames") or 0)
        time.sleep(1.0)
        after_probe = call(base, "/evaluate", {"expression": PROBE}).get("data", {}).get("result") or {}
        after = int(after_probe.get("frames") or 0)
        print(f"frames: {before} -> {after}", file=sys.stderr)
        return EXIT_OK if after > before else EXIT_FAILED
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