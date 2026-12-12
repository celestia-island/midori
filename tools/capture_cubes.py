#!/usr/bin/env python3
"""capture_cubes.py — three.js frames and cube parameters for
`webgl_interactive_cubes`, over CDP, from a seeded adapter.

The official example places, colours, rotates and scales 2000 cubes with
`Math.random()`, so no two loads draw the same picture. The adapter
(harness/webgl_interactive_cubes.html, served from the runtime root) replaces
`Math.random` with mulberry32 at a fixed seed and exposes the scene as
`window.__official`; everything else is the example's own.

This tool does two things with that page:

  * writes the 2000 cubes' numbers (position, rotation, scale, colour, name)
    to a JSON file, which becomes the midori scene's content;
  * captures frame 1 and frame 61 of the loop (camera theta 0.1 and 6.1
    degrees) at a given viewport with the pointer at the screen centre — the
    frame the hover turns one cube red — so a board can compare midori's
    picture against three.js's for the same 2000 cubes.

    python3 tools/capture_cubes.py --port 9333 --out scenes/threejs/webgl_interactive_cubes/reference

Exit codes: 0 both frames and the parameters written / 1 the browser or page
did not cooperate / 2 the arguments could not be used.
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

# Which page to capture. The two cubes examples share this tool because they
# share everything but the camera, and both adapters are the upstream page with
# the same two reproducibility changes.
HARNESS_NAME = "webgl_interactive_cubes"
# The browser runtime root: the directory an http server is started in, where
# build/, examples/ and files/ are symlinks to the pinned upstream and harness/
# holds the adapter pages. It is on the development host only;
# MIDORI_THREEJS_RUNTIME points the capture at another copy.
RUNTIME = Path(os.environ.get("MIDORI_THREEJS_RUNTIME", "/mnt/work/midori-threejs-runtime-r185"))
URL = f"http://127.0.0.1:39491/harness/{HARNESS_NAME}.html"
HARNESS = RUNTIME / f"harness/{HARNESS_NAME}.html"
SEED = 185
FRAMES = (1, 61)  # render() calls from load; frame k has theta = 0.1 * k

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2


class CaptureFailed(Exception):
    """The browser or the page did not produce what was asked. The message says why."""


class Page:
    """One CDP page: navigate, wait for the adapter, evaluate."""

    def __init__(self, port: int, width: int, height: int):
        import websocket  # local import: only run where a browser is

        tabs = json.load(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=5))
        page = next((t for t in tabs if t["type"] == "page"), None)
        if page is None:
            raise CaptureFailed(f"no page tab on port {port}")
        origin = f"http://127.0.0.1:{port}"
        self.ws = websocket.create_connection(page["webSocketDebuggerUrl"], timeout=120, origin=origin)
        self.counter = 0
        self.call("Page.enable")
        self.call("Emulation.setDeviceMetricsOverride", width=width, height=height, deviceScaleFactor=1, mobile=False)

    def call(self, method: str, **params):
        self.counter += 1
        self.ws.send(json.dumps({"id": self.counter, "method": method, "params": params}))
        while True:
            message = json.loads(self.ws.recv())
            if message.get("id") == self.counter:
                if "error" in message:
                    raise CaptureFailed(f"{method}: {message['error']}")
                return message.get("result", {})

    def evaluate(self, expression: str):
        result = self.call("Runtime.evaluate", expression=expression, returnByValue=True, awaitPromise=True)
        if "exceptionDetails" in result:
            raise CaptureFailed(f"page raised: {result['exceptionDetails'].get('exception', {}).get('description')}")
        return result.get("result", {}).get("value")

    def load(self) -> None:
        """Navigate to the adapter and wait until it has rendered once."""
        self.call("Page.navigate", url=URL)
        deadline = time.time() + 60
        while time.time() < deadline:
            try:
                if self.evaluate("typeof window.__official === 'object' && !!window.__official.renderer"):
                    break
            except CaptureFailed:
                pass
            time.sleep(0.25)
        else:
            raise CaptureFailed("the adapter never exposed window.__official")

    def close(self) -> None:
        try:
            self.call("Emulation.clearDeviceMetricsOverride")
        except Exception:
            pass
        self.ws.close()


def cube_parameters(page: Page) -> dict:
    """The 2000 cubes as the adapter built them, and the seed that built them."""
    return page.evaluate("""(() => { const o = window.__official; const r = (v) => +v.toFixed(6);
        return { seed: o.SEED, count: o.scene.children.filter(c => c.isMesh).length,
                 light: { position: o.light.position.toArray().map(r), intensity: o.light.intensity, color: '#' + o.light.color.getHexString() },
                 background: '#' + o.scene.background.getHexString(),
                 camera: { fov: o.camera.fov, near: o.camera.near, far: o.camera.far, radius: o.radius },
                 cubes: o.scene.children.filter(c => c.isMesh).map(c => ({ name: c.name,
                     position: c.position.toArray().map(r), rotation: [c.rotation.x, c.rotation.y, c.rotation.z].map(r),
                     scale: c.scale.toArray().map(r), color: '#' + c.material.color.getHexString() })) }; })()""")


def capture_frame(page: Page, k: int, pointer: tuple[float, float]) -> tuple[bytes, dict]:
    """Render() k times from a fresh load with the pointer where given, then
    read the canvas in the same evaluate — WebGL clears the buffer after the
    frame unless read before the compositor takes it."""
    page.load()
    page.evaluate(f"window.__official.pointer.set({pointer[0]}, {pointer[1]})")
    page.evaluate(f"for (let i = 0; i < {k}; i++) window.__official.render();")
    data = page.evaluate("""(() => { const o = window.__official; o.renderer.render(o.scene, o.camera);
        return o.renderer.domElement.toDataURL('image/png'); })()""")
    if not isinstance(data, str) or not data.startswith("data:image/png;base64,"):
        raise CaptureFailed(f"frame {k}: no PNG data URL")
    state = page.evaluate("""(() => { const o = window.__official; const gl = o.renderer.getContext();
        const ext = gl.getExtension('WEBGL_debug_renderer_info');
        return { theta: o.theta, hovered: o.INTERSECTED ? o.INTERSECTED.name : null,
                 camera: o.camera.position.toArray(), canvas: [o.renderer.domElement.width, o.renderer.domElement.height],
                 renderer: ext ? gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) : 'unknown',
                 pointer: [o.pointer.x, o.pointer.y], seed: o.SEED, frame: o.theta / 0.1 }; })()""")
    return base64.b64decode(data.split(",", 1)[1]), state


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__ and __doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=9333)
    parser.add_argument("--width", type=int, default=1280)
    parser.add_argument("--height", type=int, default=720)
    parser.add_argument("--harness", default=HARNESS_NAME,
                        help="the adapter page under harness/ to capture (default: webgl_interactive_cubes)")
    parser.add_argument("--out", type=Path, help="where the frames and cubes.json go (required unless --selftest)")
    parser.add_argument("--selftest", action="store_true")
    arguments = parser.parse_args(argv)
    if arguments.selftest:
        return selftest()
    if arguments.out is None:
        parser.error("--out is required")
    if arguments.width <= 0 or arguments.height <= 0:
        print("capture-cubes: width and height must be positive", file=sys.stderr)
        return EXIT_UNUSABLE
    arguments.out.mkdir(parents=True, exist_ok=True)
    if arguments.harness != HARNESS_NAME:
        global URL, HARNESS
        URL = f"http://127.0.0.1:39491/harness/{arguments.harness}.html"
        HARNESS = RUNTIME / f"harness/{arguments.harness}.html"
        if not HARNESS.is_file():
            print(f"capture-cubes: {HARNESS} is not there — set MIDORI_THREEJS_RUNTIME to the runtime root", file=sys.stderr)
            return EXIT_UNUSABLE
    try:
        page = Page(arguments.port, arguments.width, arguments.height)
        try:
            page.load()
            parameters = cube_parameters(page)
            states = {}
            for k in FRAMES:
                png, state = capture_frame(page, k, (0.0, 0.0))
                (arguments.out / f"three-frame-{k:03d}-{arguments.width}x{arguments.height}.png").write_bytes(png)
                states[f"{k:03d}"] = state
        finally:
            page.close()
    except CaptureFailed as error:
        print(f"capture-cubes: {error}", file=sys.stderr)
        return EXIT_FAILED
    (arguments.out / "cubes.json").write_text(json.dumps(parameters, indent=1) + "\n", encoding="utf-8")
    (arguments.out / f"capture-state-{arguments.width}x{arguments.height}.json").write_text(
        json.dumps({"frames": states, "pointer": [0.0, 0.0], "seed": SEED}, indent=2) + "\n", encoding="utf-8")
    print(f"capture-cubes: {parameters['count']} cubes, seed {parameters['seed']}; frames {', '.join(f'{k:03d}' for k in FRAMES)} "
          f"at {arguments.width}x{arguments.height}; hovered {[states[f'{k:03d}']['hovered'] for k in FRAMES]}")
    return EXIT_OK


def cubes_match_glb(cubes_path: Path, glb_path: Path, tolerance: float = 2e-6) -> list[str]:
    """Where the exported parameters and the exported scene disagree.

    midori loads the GLB; the reference frames were drawn from the numbers in
    cubes.json. If the two ever drift apart, the comparison is between two
    different sets of cubes and no board could say so. Every cube must be in
    both, by name, with the same position, scale, rotation (as a matrix —
    the GLB stores column-major matrices, not TRS) and colour (the GLB in
    linear, the JSON in sRGB hex). Returns the disagreements; empty is agree.
    """
    import struct

    complaints: list[str] = []
    raw = glb_path.read_bytes()
    if raw[:4] != b"glTF":
        return [f"{glb_path}: not a GLB"]
    json_length = struct.unpack_from("<I", raw, 12)[0]
    document = json.loads(raw[20 : 20 + json_length])
    all_nodes = document["nodes"]
    nodes = {n["name"]: n for n in all_nodes if n.get("name", "").startswith("cube_")}
    # The ortho example names no cubes, so its export has no `cube_*` names.
    # Pairing by name would then find nothing and verify nothing — a check that
    # passes because it did not run. Pair by position instead, which is the
    # order the export wrote and the order the page created them in.
    if not nodes:
        carried = [n for n in all_nodes if "mesh" in n]
        nodes = {str(i): n for i, n in enumerate(carried)}
    cubes = json.loads(cubes_path.read_text(encoding="utf-8"))["cubes"]
    names_json = {c["name"] for c in cubes}
    # `webgl_interactive_cubes_ortho` names no cubes upstream, so its export
    # carries none and its parameters carry empty names. Names are an identity
    # convenience, not a claim about the scene: when the page gives none, the
    # pairs are matched in order instead, which is the order the export wrote.
    named = bool(names_json - {""})
    if named and names_json != set(nodes):
        complaints.append(f"names differ: only in json {sorted(names_json - set(nodes))[:3]}, only in glb {sorted(set(nodes) - names_json)[:3]}")
    if not nodes:
        complaints.append(f"{glb_path}: no mesh-carrying nodes to compare against")
    def srgb_to_linear(u: float) -> float:
        return u / 12.92 if u <= 0.04045 else ((u + 0.055) / 1.055) ** 2.4
    def rotation_matrix(rx: float, ry: float, rz: float) -> list[float]:
        # three.js Matrix4.makeRotationFromEuler for order 'XYZ', in the
        # column-major order `elements` (and so the glTF matrix) uses. Taken
        # from the r185 source and checked against a live makeRotationFromEuler
        # on cube_0: euler (1.9131832668, 2.1151304179, 3.7903194041) gives
        # elements [0.4126495274, -0.4392758105, -0.7979706322, -0.3128697438,
        # 0.7543852927, -0.5770748249, 0.8554723204, 0.4877905210,
        # 0.1738606242], every element within 1e-12. (cubes-r2 re-derived it
        # independently; an earlier note here credited cube_1 too, whose euler
        # had been copied with rz 3.32 instead of the equivalent -2.96.)
        import math
        cx, sx = math.cos(rx), math.sin(rx)
        cy, sy = math.cos(ry), math.sin(ry)
        cz, sz = math.cos(rz), math.sin(rz)
        return [
            cy * cz, cx * sz + sx * sy * cz, sx * sz - cx * sy * cz,   # column 0
            -cy * sz, cx * cz - sx * sy * sz, sx * cz + cx * sy * sz,  # column 1
            sy, -sx * cy, cx * cy,                                      # column 2
        ]
    materials = document["materials"]
    for index, cube in enumerate(cubes):
        node = nodes.get(cube["name"]) if named else nodes.get(str(index))
        if node is None:
            continue
        matrix = node.get("matrix")
        if matrix is None:
            complaints.append(f"{cube['name']}: node has no matrix (TRS nodes are not what this exporter wrote)")
            continue
        position = matrix[12:15]
        for a, b in zip(position, cube["position"]):
            if abs(a - b) > tolerance:
                complaints.append(f"{cube['name']}: position {position} vs {cube['position']}")
        for c in range(3):
            scale = (matrix[c * 4] ** 2 + matrix[c * 4 + 1] ** 2 + matrix[c * 4 + 2] ** 2) ** 0.5
            if abs(scale - cube["scale"][c]) > tolerance:
                complaints.append(f"{cube['name']}: scale column {c} {scale:.6f} vs {cube['scale'][c]}")
        expected = rotation_matrix(*cube["rotation"])
        for c in range(3):
            for r in range(3):
                unit = matrix[c * 4 + r] / cube["scale"][c]
                if abs(unit - expected[c * 3 + r]) > 1e-4:
                    complaints.append(f"{cube['name']}: rotation[{r}][{c}] {unit:.6f} vs {expected[c * 3 + r]:.6f}")
        # glTF puts the material on the mesh primitive, not the node.
        primitive = document["meshes"][node["mesh"]]["primitives"][0]
        factor = materials[primitive["material"]]["pbrMetallicRoughness"]["baseColorFactor"]
        hex = cube["color"].lstrip("#")
        linear = [srgb_to_linear(int(hex[i : i + 2], 16) / 255) for i in (0, 2, 4)]
        for a, b in zip(factor[:3], linear):
            if abs(a - b) > 1e-6:
                complaints.append(f"{cube['name']}: colour {factor[:3]} vs linear of {cube['color']}")
        if len(complaints) > 20:
            complaints.append("…")
            break
    return complaints


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    expect(FRAMES == (1, 61), "frames are the loop's 1st and 61st: theta 0.1 and 6.1 degrees")
    expect(SEED == 185, "the seed is pinned, and is the r185 of the upstream")
    if HARNESS.is_file():
        text = HARNESS.read_text(encoding="utf-8")
        expect("Math.random = seededRandom( SEED )" in text, "the adapter replaces Math.random with the seeded generator")
        expect("for ( let i = 0; i < 2000; i ++ )" in text, "and keeps the example's 2000 cubes")
        expect("scene.background = new THREE.Color( 0xf0f0f0 )" in text, "the background is the example's")
        expect("new THREE.DirectionalLight( 0xffffff, 3 )" in text, "so is the light")
        expect("theta += 0.1;" in text, "so is the camera's step")
        expect("INTERSECTED.material.emissive.setHex( 0xff0000 )" in text, "and the hover's red")
    else:
        print("capture-cubes selftest: harness page not on this host; its checks skipped "
              "(set MIDORI_THREEJS_RUNTIME to run them)", file=sys.stderr)
    # The two artefacts midori and three.js respectively read must describe
    # the same 2000 cubes (cubes-r1: nothing checked this, and a drifted
    # position survived every gate).
    reference = Path(__file__).resolve().parent.parent / "scenes/threejs/webgl_interactive_cubes/reference"
    cubes_path, glb_path = reference / "cubes.json", reference.parent / "cubes.glb"
    # Both artefacts are committed; a selftest that cannot find them is wrong
    # about where it is, not a selftest that gets to skip (cubes-r2: deleting
    # either one left 8/8 green).
    expect(cubes_path.is_file() and glb_path.is_file(), f"the cubes artefacts are beside the tool: {cubes_path}, {glb_path}")
    if cubes_path.is_file() and glb_path.is_file():
        disagreements = cubes_match_glb(cubes_path, glb_path)
        expect(not disagreements, f"cubes.json and cubes.glb describe the same cubes: {disagreements[:3]}")
        # And the check has teeth: a moved cube is noticed.
        import copy
        import tempfile
        original = json.loads(cubes_path.read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory(prefix="capture-cubes-selftest-") as scratch:
            moved = copy.deepcopy(original)
            moved["cubes"][0]["position"][0] += 0.5
            (Path(scratch) / "moved.json").write_text(json.dumps(moved), encoding="utf-8")
            expect(len(cubes_match_glb(Path(scratch) / "moved.json", glb_path)) >= 1, "a moved cube is a disagreement")
            recoloured = copy.deepcopy(original)
            recoloured["cubes"][1]["color"] = "#000001"
            (Path(scratch) / "recoloured.json").write_text(json.dumps(recoloured), encoding="utf-8")
            expect(len(cubes_match_glb(Path(scratch) / "recoloured.json", glb_path)) >= 1, "a recoloured cube is a disagreement")

    # The ortho example names no cubes, so its pairs are matched by order. That
    # path has to be exercised too, or the check it enables runs nowhere: a
    # first version keyed the GLB nodes by their index in the whole table, the
    # scene root shifted every key by one, and 37 cubes were compared against
    # the wrong node.
    ortho = Path(__file__).resolve().parent.parent / "scenes/threejs/webgl_interactive_cubes_ortho"
    ortho_json, ortho_glb = ortho / "reference/cubes.json", ortho / "cubes.glb"
    expect(ortho_json.is_file() and ortho_glb.is_file(), f"the ortho artefacts are beside the tool: {ortho_json}")
    if ortho_json.is_file() and ortho_glb.is_file():
        expect(not cubes_match_glb(ortho_json, ortho_glb),
               "the unnamed export is matched by order and still agrees")
        import copy
        import tempfile
        original = json.loads(ortho_json.read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory(prefix="capture-cubes-selftest-") as scratch:
            moved = copy.deepcopy(original)
            moved["cubes"][7]["position"][2] += 0.25
            (Path(scratch) / "moved.json").write_text(json.dumps(moved), encoding="utf-8")
            expect(len(cubes_match_glb(Path(scratch) / "moved.json", ortho_glb)) >= 1,
                   "an unnamed cube that moved is still a disagreement")
    print(f"capture-cubes selftest: {checks} assertions passed", file=sys.stderr)
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
