#!/usr/bin/env python3
"""mcp-shot — ask the real server for a picture of the scene, and check what comes back.

`scene.shot` is the one verb whose answer is about pixels, so it is the one verb
a document test cannot vouch for. This tool launches the real binary on a real
scene with `--serve-mcp`, talks the Model Context Protocol to it on its standard
streams (the same client shape `mcp_session.py` uses), and checks the things
that make a shot a shot:

  - the same camera at the same instant, shot twice, hashes the same;
  - another instant hashes differently, and so does another camera;
  - by default the answer carries no picture — the digest and the file do the
    talking, and the file's bytes hash to the digest they were given;
  - `inline: true` adds the picture, and its bytes hash to the same digest;
  - every refusal is readable: a camera the scene does not name (with the ones
    it does), a digest the scene is past, a name that is not one `.png`
    beside the scene, and a name that walks out of it;
  - a picture is not an edit: the revision never moves.

    python3 tools/mcp_shot.py
    python3 tools/mcp_shot.py --selftest

The scene is built in a scratch directory and deleted after: one animated cube
(so `at` decides where it stands), two offscreen cameras of different sizes
(so the camera and the size of the picture can be told apart), and the same
`cube.glb` the session scene uses.

Exit codes: 0 every check held / 1 a check failed / 2 the lane could not be
used / 3 a prerequisite is missing or the binary did not run. Every command is
run without a shell.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
from mcp_session import EXIT_FAILED, EXIT_PREREQUISITE, EXIT_UNUSABLE, Lines, Session  # noqa: E402
from mcp_session import Failed, judge, window_of  # noqa: E402
from proctree import end_tree  # noqa: E402
import check_still  # noqa: E402
import still  # noqa: E402

PROTOCOL = "2026-07-28"

# The scene under test. The cube sways exactly as the film scene's does, so a
# pinned `at` decides where it stands; the two cameras are deliberately not
# the same shape, so the picture on disk tells which eye took it.
SCENE = """\
schema = 1
id = "shot"

[window]
title = "midori — shot"
width = 320
height = 240
background = "#0b1020"

[camera]
mode = "3d"
fov = 45.0
position = [0.0, 1.2, 5.4]
look_at = [0.0, 0.0, 0.0]

[[cameras]]
id = "left"
mode = "3d"
fov = 45.0
position = [-2.0, 0.0, 5.4]
look_at = [0.0, 0.0, 0.0]
width = 320
height = 200

[[cameras]]
id = "right"
mode = "3d"
fov = 45.0
position = [2.0, 0.0, 5.4]
look_at = [0.0, 0.0, 0.0]
width = 200
height = 320

[[nodes]]
id = "cube"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
color = "#58a6ff"

[[nodes]]
id = "sway"
kind = "anim.track"
[nodes.config]
target = "cube"
axis = "x"
keys = [[0.0, -1.5], [2.0, 1.5], [4.0, -1.5]]
mode = "loop"
"""


def sha256_hex(data: bytes) -> str:
    """The digest the verb spells: `sha256:` over the picture's own bytes."""
    return "sha256:" + hashlib.sha256(data).hexdigest()


def build_scene(scratch: Path) -> Path:
    """Writes the lane's scene into `scratch`, with the cube it names."""
    shutil.copyfile(ROOT / "scenes" / "mcp" / "cube.glb", scratch / "cube.glb")
    scene = scratch / "shot.toml"
    scene.write_text(SCENE, encoding="utf-8")
    return scene


class Checks:
    """The lane's own count, so a green run says how much it checked."""

    def __init__(self) -> None:
        self.count = 0

    def expect(self, condition: bool, what: str) -> None:
        self.count += 1
        if not condition:
            raise Failed(what)


def call(session: Session, name: str, arguments: dict) -> dict:
    """One `tools/call`, answered. Refusals come back as results, not errors."""
    answer = session.request(
        "tools/call", {"name": name, "arguments": arguments}
    )
    if answer.get("error") is not None:
        raise Failed(f"{name}: the transport refused: {answer['error']}")
    return answer["result"]


def body(result: dict, checks: Checks, what: str) -> dict:
    """The verb's own JSON; the protocol's `structuredContent`."""
    checks.expect(result.get("isError") is False, f"{what}: refused: {shown(result)[:200]}")
    structured = result.get("structuredContent")
    checks.expect(isinstance(structured, dict), f"{what}: no structured answer")
    return structured


def refused(result: dict, checks: Checks, what: str) -> tuple[dict, str]:
    """A refusal, as the text the model would read."""
    checks.expect(result.get("isError") is True, f"{what}: should have been refused: {shown(result)[:200]}")
    content = result.get("content") or []
    text = " ".join(str(item.get("text", "")) for item in content if isinstance(item, dict))
    checks.expect(bool(text), f"{what}: a refusal with no words in it")
    return result, text


def shown(value: object) -> str:
    return json.dumps(value, sort_keys=True, ensure_ascii=False)


def shot(
    session: Session, checks: Checks, camera: str | None, at: float, **arguments: object
) -> dict:
    """One `scene.shot`, answered with its body or failed."""
    ask: dict = {}
    if camera is not None:
        ask["camera"] = camera
    if at is not None:
        ask["at"] = at
    ask.update(arguments)
    return body(call(session, "scene.shot", ask), checks, shown(ask)[:80])


def xvfb_of(window: tuple[int, int]) -> tuple[subprocess.Popen, str] | None:
    """An Xvfb of this lane's own, on a display nothing else claims.

    `xvfb-run -a` races the leftovers of lanes that died mid-run: a display
    whose lock file stands but whose server is long gone makes Xvfb refuse to
    start, and the windowed binary dies at its event loop before the first
    answer. So the lane starts its own server on the first number with neither
    a lock nor a socket, and takes it down with the rest of the tree.
    """
    width, height = window[0] + 160, window[1] + 160
    for number in range(200, 280):
        lock = Path(f"/tmp/.X{number}-lock")
        socket = Path(f"/tmp/.X11-unix/X{number}")
        if lock.exists() or socket.exists():
            continue
        log = open(f"/tmp/.mcp-shot-X{number}.log", "wb")
        xvfb = subprocess.Popen(
            ["Xvfb", f":{number}", "-screen", "0", f"{width}x{height}x24"],
            start_new_session=True,
            stdout=log,
            stderr=log,
        )
        for _ in range(100):
            if socket.exists():
                return xvfb, f":{number}"
            if xvfb.poll() is not None:
                break
            time.sleep(0.05)
        xvfb.terminate()
    return None


def run(out: Path, timeout: int) -> int:
    scratch = Path(tempfile.mkdtemp(prefix="mcp-shot-"))
    scene = build_scene(scratch)
    window = window_of(scene)
    extra_env: dict = {}
    xvfb: subprocess.Popen | None = None
    if os.environ.get("DISPLAY"):
        # A display of this session's own is as good as one of the lane's.
        pass
    else:
        taken = xvfb_of(window)
        if taken is None:
            print("mcp-shot: no display and no free Xvfb display; cannot run the windowed lane", file=sys.stderr)
            shutil.rmtree(scratch, ignore_errors=True)
            return EXIT_PREREQUISITE
        xvfb, display = taken
        extra_env["DISPLAY"] = display
    command = [
        "cargo",
        "run",
        "--quiet",
        "--offline",
        "--locked",
        "--package",
        "midori-cli",
        "--",
        "run",
        str(scene),
        "--serve-mcp",
    ]
    print(f"mcp-shot: {shlex.join(command)}", file=sys.stderr)
    out.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    checks = Checks()
    try:
        with open(out / "stderr.log", "wb") as errors, open(
            out / "transcript.jsonl", "w", encoding="utf-8"
        ) as log:
            try:
                process = subprocess.Popen(
                    command,
                    cwd=ROOT,
                    start_new_session=True,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=errors,
                    text=True,
                    encoding="utf-8",
                    bufsize=1,
                    env={**os.environ, **extra_env},
                )
            except FileNotFoundError as error:
                # The contract in the docstring says prerequisite, not
                # traceback: no cargo, no lane.
                print(f"mcp-shot: cannot run the binary's lane: {error}", file=sys.stderr)
                shutil.rmtree(scratch, ignore_errors=True)
                return EXIT_PREREQUISITE
            session = Session(
                "modern",
                Lines(process.stdout.fileno()),
                Lines(process.stdin.fileno()),
                log,
                timeout=timeout,
            )
            try:
                lane(session, checks, scratch)
            finally:
                try:
                    os.close(process.stdin.fileno())
                except OSError:
                    pass
                try:
                    code = process.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    code = "killed"
                    checks.count += 0
                    print("mcp-shot: the server did not exit within 30 s", file=sys.stderr)
                end_tree(process)
            if xvfb is not None:
                end_tree(xvfb)
        if code != 0:
            raise Failed(f"the server exited with {code}, expected 0")
    except Failed as error:
        print(f"✗ {error}", file=sys.stderr)
        print(f"mcp-shot: failed after {checks.count} checks", file=sys.stderr)
        shutil.rmtree(scratch, ignore_errors=True)
        return EXIT_FAILED
    shutil.rmtree(scratch, ignore_errors=True)
    seconds = time.monotonic() - started
    print(
        f"mcp-shot: {checks.count} checks in {seconds:.1f} s — every shot checked out",
        file=sys.stderr,
    )
    return 0


def lane(session: Session, checks: Checks, scratch: Path) -> None:
    """The checks themselves, in the order a model would meet them."""
    # The surface is what the docs say it is.
    listed = session.request("tools/list", {})
    wrong = judge(listed, {"tools": 11}, "tools/list")
    checks.expect(not wrong, f"tools/list: {wrong}")
    # What the scene says it is: the cameras, and the digest the shots are
    # pinned against.
    described = body(call(session, "scene.describe", {}), checks, "scene.describe")
    checks.expect(
        described["cameras"]
        == [
            {"id": "left", "width": 320, "height": 200, "mode": "ThreeD"},
            {"id": "right", "width": 200, "height": 320, "mode": "ThreeD"},
        ],
        f"the cameras: {shown(described['cameras'])}",
    )
    checks.expect(described["revision"] == 1, "the scene opens at revision 1")
    digest = described["digest"]

    # The identity pin: one camera, one instant, two shots, one digest.
    first = shot(session, checks, "left", 1.5, expect_digest=digest)
    checks.expect(first["camera"] == "left", f"camera: {first['camera']}")
    checks.expect(first["at"] == 1.5, f"at: {first['at']}")
    checks.expect(first["width"] == 320 and first["height"] == 200, f"size: {first}")
    checks.expect(first["mime"] == "image/png", f"mime: {first['mime']}")
    checks.expect("png_b64" not in first, f"the default answers no picture: {first}")
    out_path = Path(first["out_path"])
    checks.expect(out_path.is_file(), f"the file stands: {out_path}")
    on_disk = out_path.read_bytes()
    checks.expect(first["shot_digest"] == sha256_hex(on_disk), "the file's bytes hash to the digest")
    checks.expect(out_path == scratch / "shot-1.5.png", f"the name: {out_path}")
    image = check_still.load_image(out_path)
    checks.expect(image.size == (320, 200), f"the picture is its size: {image.size}")

    second = shot(session, checks, "left", 1.5, expect_digest=digest)
    checks.expect(
        second["shot_digest"] == first["shot_digest"],
        f"one camera at one instant: {second['shot_digest']} vs {first['shot_digest']}",
    )

    # Another instant: the cube has moved, so the picture has.
    later = shot(session, checks, "left", 3.0)
    checks.expect(
        later["shot_digest"] != first["shot_digest"],
        "another instant is another picture",
    )
    # Another camera: another eye, another size, another picture.
    other = shot(session, checks, "right", 1.5)
    checks.expect(
        other["shot_digest"] not in (first["shot_digest"], later["shot_digest"]),
        "another camera is another picture",
    )
    checks.expect(other["width"] == 200 and other["height"] == 320, f"size: {other}")
    checks.expect(other["camera"] == "right", f"camera: {other['camera']}")

    # Inline is a request: the picture comes back, and hashes to its digest.
    inlined = shot(session, checks, "left", 1.5, inline=True)
    checks.expect("png_b64" in inlined, "an asked-for picture is in the answer")
    decoded = base64.b64decode(inlined["png_b64"])
    checks.expect(
        inlined["shot_digest"] == sha256_hex(decoded),
        "the inlined bytes hash to the digest they were given",
    )

    # A negative instant is renderable: the renderer reads `--at=-0.5` as
    # one element, and the picture on disk hashes to the digest it was given.
    before_zero = shot(session, checks, "left", -0.5)
    checks.expect(before_zero["at"] == -0.5, f"negative at: {before_zero['at']}")
    checks.expect(before_zero["width"] == 320, f"size: {before_zero}")
    negative_file = Path(before_zero["out_path"]).read_bytes()
    checks.expect(
        before_zero["shot_digest"] == sha256_hex(negative_file),
        "the negative instant's file hashes to its digest",
    )

    # A picture is not an edit: nothing above moved the revision.
    after = body(call(session, "scene.describe", {}), checks, "scene.describe after")
    checks.expect(after["revision"] == 1, "shots consume no revision")

    # The refusals, each readable enough to correct.
    _, text = refused(call(session, "scene.shot", {"camera": "nope", "at": 1.5}), checks, "no camera")
    checks.expect("no camera has id `nope`" in text, f"names the miss: {text}")
    checks.expect("left" in text and "right" in text, f"names the ones there are: {text}")
    _, text = refused(
        call(session, "scene.shot", {"at": 1.5, "expect_digest": "0" * 64}),
        checks,
        "stale digest",
    )
    checks.expect(digest in text, f"names what the scene is: {text}")
    _, text = refused(
        call(session, "scene.shot", {"at": 1.5, "out_path": "shot.bmp"}), checks, "not a png"
    )
    checks.expect(".png" in text, f"says what it writes: {text}")
    _, text = refused(
        call(session, "scene.shot", {"at": 1.5, "out_path": "../escape.png"}),
        checks,
        "a name that walks",
    )
    checks.expect("walks one" in text or "beside the scene" in text, f"refuses the walk: {text}")


def selftest() -> int:
    """The parts a lane needs no renderer for."""
    checks = Checks()
    # The scene is a valid document, and the two eyes are the sizes the lane
    # pins: a spec that drifted would fail later and less readably.
    spec = tomllib.loads(SCENE)
    checks.expect(spec["id"] == "shot", "the scene's id")
    checks.expect(
        [(c["id"], c["width"], c["height"]) for c in spec["cameras"]]
        == [("left", 320, 200), ("right", 200, 320)],
        "the two cameras",
    )
    checks.expect(spec["nodes"][1]["config"]["mode"] == "loop", "the track loops")
    # The digest the verb spells, against the vector RFC 6234 publishes.
    checks.expect(
        sha256_hex(b"abc")
        == "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "the digest spelling",
    )
    print(f"mcp-shot: {checks.count} selftest checks pass", file=sys.stderr)
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true", help="check the lane's own parts")
    parser.add_argument("--out", type=Path, default=ROOT / "target" / "mcp-shot", help="where the transcript goes")
    parser.add_argument("--timeout", type=int, default=120, help="seconds one answer may take")
    arguments = parser.parse_args()
    if arguments.selftest:
        return selftest()
    return run(arguments.out, arguments.timeout)


if __name__ == "__main__":
    sys.exit(main())
