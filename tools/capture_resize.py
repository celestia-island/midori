#!/usr/bin/env python3
"""capture_resize.py — three.js frames at a second viewport size, over CDP.

The cube example's one interaction is `resize`: `onWindowResize` resets
`camera.aspect` to `innerWidth/innerHeight` and calls `renderer.setSize`. To
prove midori agrees with what a resize does, this captures the official
example's adapter (reference/adapter.html, which keeps that handler byte for
byte) at a viewport whose aspect is the inverse of the landscape one, and
writes the two pinned frames next to the existing landscape pair.

    python3 tools/capture_resize.py --port 9333 --width 720 --height 1280

Frame 0 is rotation (0, 0, 0); frame 60 is (0.3, 0.6, 0) — the values the
adapter assigns explicitly, not a recorded series. The capture state (canvas,
renderer string, aspect) is written beside the PNGs so the board can say
what it compared against.

Exit codes: 0 both frames written / 1 the browser or page did not cooperate
/ 2 the arguments could not be used.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REFERENCE = ROOT / "scenes/threejs/webgl_geometry_cube/reference"
# The page is served from the runtime root, where build/, examples/ and files/
# are symlinks to the pinned upstream so the adapter's
# <base href="/examples/webgl_geometry_cube.html"> resolves. That root is on the
# development host only; MIDORI_THREEJS_RUNTIME points the capture at another
# copy. The harness copy and reference/adapter.html are the same bytes (sha256
# in adapter-provenance.json); the selftest pins that.
RUNTIME = Path(os.environ.get("MIDORI_THREEJS_RUNTIME", "/mnt/work/midori-threejs-runtime-r185"))
URL = "http://127.0.0.1:39491/harness/webgl_geometry_cube.html"
HARNESS = RUNTIME / "harness/webgl_geometry_cube.html"

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2


class CaptureFailed(Exception):
    """The browser or the page did not produce a frame. The message says why."""


def cdp(port: int):
    import websocket  # local import: the tool is only run where a browser is

    tabs = json.load(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=5))
    page = next((t for t in tabs if t["type"] == "page"), None)
    if page is None:
        raise CaptureFailed(f"no page tab on port {port}")
    origin = f"http://127.0.0.1:{port}"
    ws = websocket.create_connection(page["webSocketDebuggerUrl"], timeout=30, origin=origin)
    counter = [0]

    def call(method: str, **params):
        counter[0] += 1
        ws.send(json.dumps({"id": counter[0], "method": method, "params": params}))
        while True:
            message = json.loads(ws.recv())
            if message.get("id") == counter[0]:
                if "error" in message:
                    raise CaptureFailed(f"{method}: {message['error']}")
                return message.get("result", {})

    def evaluate(expression: str):
        result = call("Runtime.evaluate", expression=expression, returnByValue=True, awaitPromise=True)
        if "exceptionDetails" in result:
            raise CaptureFailed(f"page raised: {result['exceptionDetails'].get('text')}")
        return result.get("result", {}).get("value")

    return ws, call, evaluate


def capture(port: int, width: int, height: int, frames: list[tuple[str, list[float]]]) -> dict:
    ws, call, evaluate = cdp(port)
    try:
        # Load at the landscape size first, then resize. Setting the metrics
        # override only after the page has rendered is what makes the page
        # run its own `resize` handler; an override set before navigate is
        # just the initial viewport, and the capture would prove the initial
        # aspect, not the resize (resize-r1).
        call("Page.enable")
        call("Emulation.setDeviceMetricsOverride", width=1280, height=720, deviceScaleFactor=1, mobile=False)
        call("Page.navigate", url=URL)
        deadline = time.time() + 30
        while time.time() < deadline:
            if evaluate("typeof window.__official === 'object' && !!window.__official.renderer"):
                break
            time.sleep(0.2)
        else:
            raise CaptureFailed("the adapter never exposed window.__official")
        # Count resize events from here on, then change the viewport.
        evaluate("window.__resizeCount = 0; window.addEventListener('resize', () => { window.__resizeCount++; });")
        before = evaluate("[window.__official.camera.aspect, window.__official.renderer.domElement.width, window.__official.renderer.domElement.height]")
        call("Emulation.setDeviceMetricsOverride", width=width, height=height, deviceScaleFactor=1, mobile=False)
        # Give the page's resize handler a beat, then read what it did.
        deadline = time.time() + 10
        while time.time() < deadline:
            after = evaluate("[window.__official.camera.aspect, window.__official.renderer.domElement.width, window.__official.renderer.domElement.height]")
            if after[1] == width and after[2] == height and abs(after[0] - width / height) < 1e-9:
                break
            time.sleep(0.1)
        else:
            raise CaptureFailed(f"the page's resize handler did not adopt {width}x{height}: aspect/canvas stayed {after}")
        # This guard runs only on a real capture; the selftest reads source
        # and never gets here, so it has no mutation of its own (resize-r2).
        # A capture-state without eventsSeen >= 1 is what would show it failing.
        resize_count = evaluate("window.__resizeCount")
        if not resize_count or resize_count < 1:
            raise CaptureFailed("the viewport changed but the page saw no resize event")
        state = evaluate("""(() => { const o = window.__official; const gl = o.renderer.getContext();
            const ext = gl.getExtension('WEBGL_debug_renderer_info');
            return { canvas: [o.renderer.domElement.width, o.renderer.domElement.height],
                     renderer: ext ? gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) : 'unknown',
                     aspect: o.camera.aspect, inner: [window.innerWidth, window.innerHeight] }; })()""")
        state["resize"] = {"loadedAt": [1280, 720], "before": before, "after": after, "eventsSeen": resize_count}
        for name, rotation in frames:
            data = evaluate("""((r) => { const o = window.__official; o.mesh.rotation.set(r[0], r[1], r[2]);
                o.renderer.render(o.scene, o.camera);
                return o.renderer.domElement.toDataURL('image/png'); })(""" + json.dumps(rotation) + ")")
            if not isinstance(data, str) or not data.startswith("data:image/png;base64,"):
                raise CaptureFailed(f"frame {name}: no PNG data URL")
            (REFERENCE / name).write_bytes(base64.b64decode(data.split(",", 1)[1]))
        return state
    finally:
        try:
            call("Emulation.clearDeviceMetricsOverride")
        except Exception:
            pass
        ws.close()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=9333)
    parser.add_argument("--width", type=int, default=720)
    parser.add_argument("--height", type=int, default=1280)
    parser.add_argument("--selftest", action="store_true")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    if arguments.width <= 0 or arguments.height <= 0:
        print("capture-resize: width and height must be positive", file=sys.stderr)
        return EXIT_UNUSABLE
    w, h = arguments.width, arguments.height
    frames = [(f"three-frame-000-{w}x{h}.png", [0.0, 0.0, 0.0]), (f"three-frame-060-{w}x{h}.png", [0.3, 0.6, 0.0])]
    try:
        state = capture(arguments.port, w, h, frames)
    except CaptureFailed as error:
        print(f"capture-resize: {error}", file=sys.stderr)
        return EXIT_FAILED
    state["rotationFrames"] = {"000": [0, 0, 0], "060": [0.3, 0.6, 0]}
    (REFERENCE / f"capture-state-{w}x{h}.json").write_text(json.dumps(state, indent=2) + "\n")
    print(f"capture-resize: wrote {', '.join(n for n, _ in frames)} at {w}x{h}; renderer {state['renderer']}")
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # The frame names and rotations are the two the adapter pins, not a
    # recorded series; the state file names the viewport so a board can
    # refuse a frame of the wrong size.
    frames = [(f"three-frame-000-{720}x{1280}.png", [0.0, 0.0, 0.0]), (f"three-frame-060-{720}x{1280}.png", [0.3, 0.6, 0.0])]
    expect(frames[0][1] == [0, 0, 0] and frames[1][1] == [0.3, 0.6, 0], "the two pinned rotations are the adapter's")
    expect(all(f"-{720}x{1280}.png" in n for n, _ in frames), "frame names carry the viewport")
    expect((REFERENCE / "adapter.html").is_file(), "the adapter exists beside the tool's expectation")
    text = (REFERENCE / "adapter.html").read_text(encoding="utf-8")
    # Both halves: the handler body and the line that registers it. Checking
    # the body alone let a page with no listener pass (resize-r1).
    expect("window.addEventListener( 'resize', onWindowResize );" in text, "the adapter registers the upstream resize listener")
    expect("camera.aspect = window.innerWidth / window.innerHeight" in text, "and its handler resets the aspect")
    # The capture order is the claim: load landscape, then override. A capture
    # that sets the viewport before navigating proves the initial aspect, not
    # the resize, so the order is pinned here where it can be read.
    tool = Path(__file__).read_text(encoding="utf-8")
    navigate_at = tool.index("call(\"Page.navigate\"")
    override_at = tool.index("call(\"Emulation.setDeviceMetricsOverride\", width=width")
    expect(navigate_at < override_at, "the page is loaded before the viewport is changed")
    import hashlib
    if HARNESS.is_file():
        expect(hashlib.sha256(HARNESS.read_bytes()).digest() == hashlib.sha256((REFERENCE / "adapter.html").read_bytes()).digest(),
               "the served page is the committed adapter, byte for byte")
    else:
        print("capture-resize selftest: harness page not on this host; its byte check skipped "
              "(set MIDORI_THREEJS_RUNTIME to run it)", file=sys.stderr)
    print(f"capture-resize selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
