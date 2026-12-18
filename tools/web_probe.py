#!/usr/bin/env python3
"""Load the packaged midori component in a real browser and read the canvas.

This is the pixel half of W3a: a unit test cannot see a pixel, and the whole
claim of `midori-web` is that a scene document reaches a WebGL 2 context
through the component model. The probe navigates shirabe to the dist, waits
for the boot to settle, and reads the canvas's centre pixel through the GL
context the component made. Background is #0b1020; a lit cube at the centre
is not that colour.

Usage: python3 tools/web_probe.py --dist <dist dir> [--port 0]
Exit codes: 0 the cube is on the canvas, 1 it is not, 2 could not run.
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
import tempfile
import threading
import time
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
    handler = lambda *a, **k: http.server.SimpleHTTPRequestHandler(*a, directory=directory, **k)  # noqa: E731
    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


# What the page answers once the component has drawn. The canvas is the one
# the component made (`#midori`); the pixel is read back through the SAME GL
# context, which the page keeps no handle to, so `getContext` is asked again
# — the DOM answers the same context object for the same canvas and kind.
PROBE = r"""
(() => {
  const canvas = document.getElementById('midori');
  if (!canvas) return {canvas: false};
  const gl = canvas.getContext('webgl2');
  if (!gl) return {canvas: true, gl: false};
  const w = gl.drawingBufferWidth, h = gl.drawingBufferHeight;
  const px = new Uint8Array(4);
  gl.readPixels(w / 2 | 0, h / 2 | 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
  const corner = new Uint8Array(4);
  gl.readPixels(2, 2, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, corner);
  return {canvas: true, gl: true, w, h, center: Array.from(px), corner: Array.from(corner),
          ready: document.documentElement.getAttribute('data-tairitsu-ready') || null,
          app: (document.getElementById('app') || {}).innerHTML?.slice(0, 200)};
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
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        wait_healthy(base, 30.0)
        call(base, "/navigate", {"url": f"http://127.0.0.1:{page_port}/index.html"})
        deadline = time.time() + args.timeout
        last = None
        while time.time() < deadline:
            last = call(base, "/evaluate", {"expression": PROBE}).get("data", {}).get("result")
            if last and last.get("canvas") and last.get("gl") and last.get("center") != [0, 0, 0, 0]:
                break
            time.sleep(0.5)
        print(json.dumps(last))
        if not last or not last.get("canvas") or not last.get("gl"):
            print("no webgl2 canvas on the page", file=sys.stderr)
            return EXIT_FAILED
        center, corner = last["center"], last["corner"]
        # The background is #0b1020 = (11, 16, 32) in sRGB, which the canvas
        # stores as written (the shader tonemaps to sRGB and the canvas is
        # not a float buffer). A lit cube at the centre is lighter than that.
        lit = center[0] + center[1] + center[2] > corner[0] + corner[1] + corner[2] + 30
        print(f"centre {center} corner {corner}: {'LIT' if lit else 'dark'}", file=sys.stderr)
        return EXIT_OK if lit else EXIT_FAILED
    finally:
        browser.terminate()
        try:
            browser.wait(timeout=10)
        except subprocess.TimeoutExpired:
            browser.kill()
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())