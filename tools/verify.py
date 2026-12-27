#!/usr/bin/env python3
"""verify — every check that needs the real binary, one command, one report.

`just gate` is the fast half: formatting, lints, unit tests, each tool's own
selftest. Nothing in it runs the binary. The checks that do — a still through a
software rasteriser, a session over the protocol, thirty seconds of sound, a
thousand steps of physics, an encode and a decode — were each a separate
command, and "everything passed" depended on remembering all of them.

This runs them in one go and prints what each one said and how long it took, so
that a claim about the whole thing has a single source.

A lane whose scene document is not in the tree is printed as SKIPPED, with the
path and the command that puts it back — not failed, and not dropped. 101
upstream three.js examples and the customer's chest-real board are archived
outside the tree now, at `MIDORI_PARITY_CORPUS` (default: the development
host's /mnt/work/midori-parity-corpus; `tools/parity_corpus.py`), and a lane
that quietly stopped being listed would guard nothing while the summary still
read "all lanes passed". The count of skipped lanes is printed for the same
reason.

    python3 tools/verify.py
    python3 tools/verify.py --only still            # lanes whose name matches
    python3 tools/verify.py --list

`just verify` calls this. It needs no `just` of its own, which matters here: the
host this was written on did not have one.

Exit codes: 0 every lane passed or was skipped / 1 a lane failed or could not
run / 2 the arguments could not be used.
"""

from __future__ import annotations

import argparse
import os
import shlex
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

# Where a lane's scene documents live, and how to bring back the ones that are
# not here any more. Read by `scene_documents` and `skip_reason` below.
SCENES = "scenes/"
RESTORE = "python3 tools/parity_corpus.py --restore"


def scene_documents(command: list[str]) -> tuple[Path, ...]:
    """The scene documents a lane's command names, resolved against the tree.

    A lane's input is in its own argv — `still scenes/hello.toml`,
    `board scenes/threejs/webgl_geometry_cube/scene.toml`, or a whole shell chain
    handed to `bash -c` — so it is read from the command instead of being listed
    a second time beside it, where the two lists would drift apart. Only paths
    under `scenes/` count: that is the corpus, while `target/pack/scene.toml` is
    an output the lane writes, not a document it needs.

    The limit is the point of reading instead of listing: a lane whose scene
    lives inside the tool it starts (the probes do) names nothing here, and this
    cannot see it. Those documents are in the tree on purpose — a probe's scene
    is product evidence, not corpus — and a probe whose scene went missing would
    fail rather than skip. That is the one shape this derivation does not cover.
    """
    found: list[Path] = []
    for part in command:
        try:
            tokens = shlex.split(part)
        except ValueError:  # an unbalanced quote must not sink the whole run
            tokens = [part]
        for token in tokens:
            if not token.endswith(".toml") or SCENES not in token:
                continue
            path = Path(token)
            found.append(path if path.is_absolute() else ROOT / path)
    return tuple(found)


class Lane:
    """One check: what it is called, the command that runs it, and its scene."""

    def __init__(
        self,
        name: str,
        command: list[str],
        *,
        headless: bool = False,
        needs: tuple[str, ...] = (),
    ) -> None:
        self.name = name
        self.command = command
        self.headless = headless
        # Prerequisites outside the tree a lane cannot make itself: the built
        # web dist and the browser it is loaded in. `skip_reason` names what is
        # missing and the command that produces it, never a silent red.
        self.needs = tuple(needs)
        unknown = tuple(need for need in self.needs if need not in NEEDS)
        if unknown:
            raise ValueError(f"lane `{name}` names unknown prerequisites: {unknown}")
        # What this lane reads. `absent` below turns a document the tree no
        # longer has into a SKIPPED line instead of a red one.
        self.scenes = scene_documents(command)

    def absent(self) -> Path | None:
        """The first document this lane names that the tree does not have."""
        for document in self.scenes:
            if not document.is_file():
                return document
        return None

    def run(self, timeout: int) -> tuple[bool, float, str]:
        environment = dict(os.environ)
        # Each lane gets its own mesa shader cache. Measured across rounds
        # 92-94: five tight-bound boards pass three isolated renders in a row
        # and fail inside a 25-minute run, and a cool re-run (a fresh process)
        # recovers nothing - the state persists across processes, which points
        # at the shared on-disk cache rather than at any process's own heat.
        # A per-lane directory makes the caches independent by construction.
        environment["MESA_SHADER_CACHE_DIR"] = str(
            Path(os.environ.get("MESA_SHADER_CACHE_DIR", "/home/lab/.cache/mesa_shader_cache"))
            / f"lane-{os.getpid()}-{abs(hash(self.name))}"
        )
        if self.headless:
            # A lane that draws into a texture must not be handed a display: if
            # it works with none, it is the lane it claims to be.
            environment.pop("DISPLAY", None)
        started = time.monotonic()
        try:
            done = subprocess.run(
                self.command,
                cwd=ROOT,
                env=environment,
                capture_output=True,
                text=True,
                timeout=timeout,
            )
        except subprocess.TimeoutExpired:
            return False, time.monotonic() - started, f"did not finish within {timeout} s"
        except OSError as error:
            return False, time.monotonic() - started, str(error)
        seconds = time.monotonic() - started
        ok, said = verdict(done.returncode, done.stderr, done.stdout)
        return ok, seconds, said


# Where the browser lanes load the packaged component from, and the command
# that writes it. `packages/midori-web/Cargo.toml` sets `output-dir` to this
# path, so the build stays under target/ like every other artifact; the
# packager CLI is `cargo install tairitsu-packager` and the scene documents it
# copies in are read from that crate's own `scenes/` directory.
WEB_DIST = "target/web"
TAIRITSU_BUILD = "tairitsu build --manifest-path packages/midori-web/Cargo.toml"


def web_dist_reason(root: Path) -> str | None:
    """Why the web lanes have no bundle to load, or None when target/web is built."""
    if (root / WEB_DIST / "index.html").is_file():
        return None
    return (
        f"{WEB_DIST}/index.html is not built; `{TAIRITSU_BUILD}` writes it "
        "(the packager CLI comes from `cargo install tairitsu-packager`, and "
        "its browser glue from the tairitsu tree)"
    )


def shirabe_reason(root: Path) -> str | None:
    """Why the browser probe cannot start a browser, or None when shirabe is on PATH."""
    del root  # the prerequisite is the machine's PATH, not this tree
    if shutil.which("shirabe") is not None:
        return None
    return (
        "shirabe is not on PATH; `npm install -g @celestia-island/shirabe` "
        "installs the headless browser the probe drives"
    )


# Every prerequisite a Lane may name (`needs=`). A name outside this table is
# refused when the lane is built, so a typo cannot quietly satisfy nothing.
NEEDS = {
    "web-dist": web_dist_reason,
    "shirabe": shirabe_reason,
}


def skip_reason(lane: "Lane", root: Path | None = None) -> str | None:
    """Why a lane cannot run on this tree, or None when it can.

    A lane whose scene document is not here is SKIPPED: not a failure (the lane
    is fine, the corpus is archived) and not a silent drop (a lane that quietly
    disappears guards nothing). The reason names the missing path and the
    command that restores it, so it is actionable without reading this file.
    A lane whose prerequisite is missing (the web dist, shirabe) is skipped the
    same way, with the command that supplies it.
    """
    absent = lane.absent()
    if absent is not None:
        try:
            shown = absent.relative_to(ROOT)
        except ValueError:  # a lane naming a path outside the tree still gets named
            shown = absent
        return f"{shown} is not in the tree; {RESTORE} puts it back"
    tree = root or ROOT
    for need in lane.needs:
        why = NEEDS[need](tree)
        if why is not None:
            return why
    return None


def pack_commands(root: Path) -> list[str]:
    """The pack lane's shell commands, for a tree rooted at `root`.

    A function rather than inline strings so that the selftest can build them
    with a **spaced** root and check the quoting of the real code. The previous
    pin quoted its own sample string: deleting one `shlex.quote` from this lane
    left the sample fully quoted, and the pin stayed green.
    """
    cargo = ["cargo", "run", "--quiet", "--offline", "--locked", "--package", "midori-cli", "--"]
    scene = shlex.quote(str(root / "scenes/bench/two.toml"))
    out = shlex.quote(str(root / "target/pack"))
    return [
        " ".join(cargo + ["pack", scene, "--out", out]),
        " ".join(cargo + ["pack", scene, "--out", out, "--check"]),
        f"{sys.executable} tools/still.py target/pack/scene.toml --headless",
        # And the picture itself, not only its colours: the cooked scene must
        # render the same bytes as the original.
        " ".join(cargo + ["render", scene, "--out", shlex.quote(str(root / "target/pack/original.png"))]),
        " ".join(cargo + ["render", shlex.quote(str(root / "target/pack/scene.toml")), "--out", shlex.quote(str(root / "target/pack/packed.png"))]),
        f"cmp {shlex.quote(str(root / 'target/pack/original.png'))} {shlex.quote(str(root / 'target/pack/packed.png'))}",
    ]


def chest_commands(root: Path) -> list[str]:
    """The chest-importer lane's shell commands, for a tree rooted at `root`."""
    cargo = ["cargo", "run", "--quiet", "--offline", "--locked", "--package", "midori-cli", "--"]
    python = sys.executable
    return [
        f"{python} tools/chest_scene.py --sample --out target/board.json",
        f"{python} tools/chest_scene.py target/board.json --out target/board.toml",
        f"cp {shlex.quote(str(root / 'scenes/bench/cube.glb'))} target/tank.glb",
        f"cp {shlex.quote(str(root / 'scenes/bench/cube.glb'))} target/pump.glb",
        " ".join(cargo + ["validate", shlex.quote(str(root / "target/board.toml"))]),
        " ".join(cargo + ["render", shlex.quote(str(root / "target/board.toml")), "--out", shlex.quote(str(root / "target/board.png"))]),
    ]


def lanes() -> list[Lane]:
    """Every lane, in the order a reader would want to see them."""
    python = sys.executable
    cargo = ["cargo", "run", "--quiet", "--offline", "--locked", "--package", "midori-cli", "--"]
    stills = [
        "scenes/hello.toml",
        "scenes/shapes.toml",
        "scenes/bench/bench.toml",
        "scenes/bench/two.toml",
        "scenes/gltf/flat.toml",
        "scenes/gltf/offset.toml",
        "scenes/gltf/first.toml",
        "scenes/gltf/second.toml",
        "scenes/anim/sway.toml",
        "scenes/anim/gait.toml",
        # The eased cube: a two-key repeat read with `interpolation = "smooth"`
        # — three.js's cubic spline, which leaves its first key with a flat
        # tangent. Its own still pins where the curve is at 0.25 s of a 2 s
        # span (one eighth of the way; pixel centroid 110.95), which is not
        # where the straight line is (centroid 150.25).
        "scenes/anim/ease.toml",
        # The hop: an `anim.vector` moving the cube on two axes at once, from
        # a middle key that is off the line — a path that stays a hop and never
        # becomes a straight line. Its own still pins where the eased curve
        # puts the cube, which is not where the linear reading does.
        "scenes/anim/hop.toml",
        # The turn: an `anim.rotation` slerping a quarter turn about Y. Its own
        # still pins the 45-degree pose at one second, where the cube's
        # silhouette is widest (x 257..382 against 271..368 unturned).
        "scenes/anim/turn.toml",
        # The morph: a cube stretched by an `anim.morph` weight from 0 to 1, so
        # the still's two edge samples are background when the weight stayed put.
        "scenes/anim/morph.toml",
        # The three interpolations a glTF clip can name — the same keys read
        # three ways, each pinned by a still at a quarter of the way.
        "scenes/anim/animated-linear.toml",
        "scenes/anim/animated-step.toml",
        "scenes/anim/animated-cubic.toml",
        # Two animated models, each playing its own glTF clip. The still's two
        # shoulder samples tell "the clip is playing" from "the model is drawn":
        # a bind-pose soldier has its shoulders where the walking one does not.
        "scenes/probes/anim-clips/scene.toml",
        "scenes/particles/dense.toml",
        "scenes/physics/balls.toml",
        # The chest board's spec: it exists to guard `native`, and a spec nothing
        # runs guards nothing. (Found by the delta review: thirteen still specs,
        # twelve lanes.)
        "scenes/chest/board.toml",
        # The lights: two matte spheres guard the scene sun/fill at mount.
        # The studio pair differs only in its environment node: `studio`
        # measures the reflected room; `studio-none` must be black, which is
        # what catches the engine leaving its default global fill enabled.
        "scenes/light/rig.toml",
        "scenes/light/studio.toml",
        "scenes/light/studio-none.toml",
        # The M0 instance: chest's real corridor board — 20 device models
        # exported from chest's own database (node-2), placed, framed and lit
        # by the state a headless browser measured off the live panel. This is
        # the "real consumer" M0 asks for; its frame meets the browser's own
        # in `board corridor` below.
        "scenes/chest-real/corridor.toml",
    ]
    found = [
        Lane(f"still {Path(scene).stem}", [python, "tools/still.py", scene]) for scene in stills
    ]
    found += [
        Lane(
            "still headless hello",
            [python, "tools/still.py", "scenes/hello.toml", "--headless"],
            headless=True,
        ),
        Lane(
            "still headless two",
            [python, "tools/still.py", "scenes/bench/two.toml", "--headless"],
            headless=True,
        ),
        # The corridor against the browser's own frames of the same board, at
        # three moments of its clock: where it stands (outline), what moves
        # (only the hologram), and what its surfaces are (patch colours).
        Lane(
            "board corridor",
            [python, "tools/board.py", "scenes/chest-real/corridor.toml"],
            headless=True,
        ),
        Lane(
            "board three cube",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_cube/scene.toml"],
            headless=True,
        ),
        # The cube example's one interaction is resize. This is the same scene
        # at 720x1280 (aspect the inverse of the landscape pair) boarded
        # against real Chrome frames of the official adapter at that size.
        Lane(
            "board three cube portrait",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_cube/scene-portrait.toml"],
            headless=True,
        ),
        # The other half of resize: the scene that declares 1280x720, opened
        # in a window and resized to 720x1280 at runtime (winit -> WindowResized
        # -> camera_system), captured and boarded against the same three.js
        # frames. The portrait board above proves the declared size; this
        # proves the event path.
        Lane(
            "resize three cube runtime",
            [python, "tools/resize_lane.py", "scenes/threejs/webgl_geometry_cube/scene.toml"],
        ),
        # What `intensity = 3` means in each engine: face-on the two agree to
        # a level (the units match), and at a slant midori is brighter because
        # Bevy's diffuse lobe is Burley, not Lambert. This lane exists because
        # round 5 recorded the 12% as a unit error and that was wrong.
        Lane("lambert probe", [python, "tools/lambert_probe.py"]),
        # Does a `[[cameras]]` entry draw its own view, and does `--target`
        # read it back at the entry's own size — the round-266 capability.
        Lane("offscreen probe", [python, "tools/offscreen_probe.py"], headless=True),
        # Can a point lamp light something 1100 units out? decay 0 reaches,
        # the physical falloff does not — the round-262 capability.
        Lane("decay probe", [python, "tools/decay_probe.py"], headless=True),
        # Do glTF line strips and point lists draw, and is the line where
        # three.js draws it? (Width is llvmpipe's, reported not bounded.)
        Lane("lines probe", [python, "tools/lines_probe.py"], headless=True),
        # The cubes example's own board: one instant, with the pointer at the
        # screen centre, against three.js's frame 001 where its own hover has
        # the cube under the pointer turned red.
        # Every scene document in the tree must still be a scene. This exists
        # because a rewrite of one of them deleted `schema` and `[window]`,
        # and every gate stayed green: no lane and no test reads that file.
        Lane(
            "every scene validates",
            [python, "tools/scenes_validate.py", "--binary", f"{target_dir()}/debug/midori"],
            headless=True,
        ),
        # The third example: the same family with an orthographic camera, which
        # is the capability this lane exists to check.
        # The Phong mode in the real scene: the second example's cloud with
        # MeshPhongMaterial, which isolates the shading from the geometry.
        # The first texture example: one pinned instant of the checkerboard
        # with its painted splotches, through the adapter + export pipeline.
        # The canvas-texture example: a runtime-painted canvas exported at the
        # pinned frame, boarded through the unlit path.
        # The spotlight-cluster example: silhouette parity, with the ambient
        # photometric gap recorded in the board file rather than bounded away.
        # The geometry catalogue: sixteen primitives through the export
        # pipeline, silhouette parity; the shading approximations are recorded
        # in the board file rather than bounded.
        Lane(
            "board geometries",
            [python, "tools/board.py", "scenes/threejs/webgl_geometries/scene.toml"],
            headless=True,
        ),
        # The extrusion example: the first board where the Lambert mode is the
        # renderer and the shading agrees (ambient + directional, no placed lamp).
        Lane(
            "board extrude shapes",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_extrude_shapes/scene.toml"],
            headless=True,
        ),
        # The simple-GI example: baked vertex colours through the unlit path —
        # the example's own subject, silhouette and shading both bounded.
        Lane(
            "board simple gi",
            [python, "tools/board.py", "scenes/threejs/webgl_simple_gi/scene.toml"],
            headless=True,
        ),
        # The texture-transform example: a rotated, repeated UV grid through
        # KHR_texture_transform, with the exporter's dropped centre folded in.
        Lane(
            "board texture rotation",
            [python, "tools/board.py", "scenes/threejs/webgl_materials_texture_rotation/scene.toml"],
            headless=True,
        ),
        # The raycaster-texture example: the board that found midori's missing
        # mipmaps; its agreement lane goes red if the chain stops being made.
        Lane(
            "board raycaster texture",
            [python, "tools/board.py", "scenes/threejs/webgl_raycaster_texture/scene.toml"],
            headless=True,
        ),
        # The soft-shadow example: Phong spheres under a shadow-casting sun in
        # fog; the PCSS penumbra gap is recorded in the board, not bounded away.
        # The skybox: six faces (three.js's mirrored file cube) and one
        # equirect image, each in four directions, against three.js's pixels.
        # The environment map: a synthetic direction sky (orientation), a
        # jpg and an .hdr (agreement; the blur is a recorded gap).
        # The clipping plane: three.js's clippingPlanes against midori's
        # `clip` document option, on a cut Phong sphere.
        Lane(
            "clipping probe",
            [python, "tools/clipping_probe.py"],
            headless=True,
        ),
        Lane(
            "envmap probe",
            [python, "tools/envmap_probe.py"],
            headless=True,
        ),
        Lane(
            "skybox probe",
            [python, "tools/skybox_probe.py"],
            headless=True,
        ),
        # The equirectangular panorama: the inverted-sphere mesh with its
        # original JPEG, UVs flipped in the GLB to keep the bytes.
        Lane(
            "board panorama equirect",
            [python, "tools/board.py", "scenes/threejs/webgl_panorama_equirectangular/scene.toml"],
            headless=True,
        ),
        # The cube panorama: six atlas-cut faces on an inside-out box.
        Lane(
            "board panorama cube",
            [python, "tools/board.py", "scenes/threejs/webgl_panorama_cube/scene.toml"],
            headless=True,
        ),
        # The VSM shadow example: a sun's and a spot's shadow through the
        # Phong mode; the blur gap is recorded in the board.
        Lane(
            "board shadowmap vsm",
            [python, "tools/board.py", "scenes/threejs/webgl_shadowmap_vsm/scene.toml"],
            headless=True,
        ),
        # The physical-lights example: units and a point shadow through the
        # PBR path; the shading and bump gaps are recorded in the board.
        Lane(
            "board lights physical",
            [python, "tools/board.py", "scenes/threejs/webgl_lights_physical/scene.toml"],
            headless=True,
        ),
        # The environment-maps example: a cube background through the skybox
        # and a chrome sphere through the reflection mode.
        Lane(
            "board materials envmaps",
            [python, "tools/board.py", "scenes/threejs/webgl_materials_envmaps/scene.toml"],
            headless=True,
        ),
        # The cubemap-mipmaps example: a hand-made mip chain against the
        # driver's, both through the reflection mode.
        Lane(
            "board materials cubemap mipmaps",
            [python, "tools/board.py", "scenes/threejs/webgl_materials_cubemap_mipmaps/scene.toml"],
            headless=True,
        ),
        # The light-probe example: one environment against three.js's envMap
        # alone (the example adds its LightProbe on top — the recorded gap).
        # The clipping-planes example: a material-plane cut through the Phong
        # mode; the shadow-side gaps are recorded in the board.
        # The clip-intersection example: fifteen shells carved by three planes
        # combined with three.js's intersection rule.
        # The minecraft example: a seeded voxel heightfield under fog, drawn
        # by the Lambert mode from a merged-mesh GLB.
        Lane(
            "board shadowmap pcss",
            [python, "tools/board.py", "scenes/threejs/webgl_shadowmap_pcss/scene.toml"],
            headless=True,
        ),
        Lane(
            "board buffergeometry indexed",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_indexed/scene.toml"],
            headless=True,
        ),
        # The dynamic lattice: 10000 nodes sharing one mesh, replayed from
        # three.js's own instanceMatrix.
        Lane(
            "board instancing dynamic",
            [python, "tools/board.py", "scenes/threejs/webgl_instancing_dynamic/scene.toml", "--timeout", "1200"],
            headless=True,
        ),
        # The teapot: the GUI's default glossy shading, pinned from a
        # self-contained harness (the example's init order is latent-buggy).
        Lane(
            "board geometry teapot",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_teapot/scene.toml"],
            headless=True,
        ),
        # The sixth LOADER-RESULT parity board: the cube_gears 3MF load,
        # AABB-centred, under the example's Z-up camera expressed in Y-up.
        Lane(
            "board loader 3mf parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_3mf_parity/scene.toml"],
            headless=True,
        ),
        # The fifth LOADER-RESULT parity board: three awaited TIFFs on unlit
        # planes — the clean control for the TGA board's lighting gap.
        Lane(
            "board loader tiff parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_texture_tiff_parity/scene.toml"],
            headless=True,
        ),
        # The Soldier at its bind pose, lit and viewed from the other side —
        # the fifth pose board, twin of the additive one.
        Lane(
            "board skinning blending pose parity",
            [python, "tools/board.py", "scenes/threejs/webgl_animation_skinning_blending_parity/scene.toml"],
            headless=True,
        ),
        # Xbot at its bind pose over its own floor — the fourth pose board.
        Lane(
            "board skinning additive pose parity",
            [python, "tools/board.py", "scenes/threejs/webgl_animation_skinning_additive_blending_parity/scene.toml"],
            headless=True,
        ),
        # RobotExpressive at its bind pose — the third pose board, a 4-skin
        # skinned model rendered whole.
        Lane(
            "board skinning morph pose parity",
            [python, "tools/board.py", "scenes/threejs/webgl_animation_skinning_morph_parity/scene.toml"],
            headless=True,
        ),
        # Twenty-five cubes a quarter turned under one AnimationObjectGroup —
        # r185 renamed the class; upstream's own page still says the old name.
        Lane(
            "board animation groups parity",
            [python, "tools/board.py", "scenes/threejs/misc_animation_groups_parity/scene.toml"],
            headless=True,
        ),
        # The first board that reproduces MOTION with midori's own anim.track —
        # the round-227 distinction made concrete.
        Lane(
            "board animation keys parity",
            [python, "tools/board.py", "scenes/threejs/misc_animation_keys_parity/scene.toml"],
            headless=True,
        ),
        # The translucent convex hull — the census's `double_sided` reason was
        # stale (midori carries doubleSided + BLEND on the native path).
        Lane(
            "board geometry convex parity",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_convex/scene.toml"],
            headless=True,
        ),
        # Nefertiti with an object-space normal map, camera-parented light.
        Lane(
            "board normalmap object space parity",
            [python, "tools/board.py", "scenes/threejs/webgl_materials_normalmap_object_space/scene.toml"],
            headless=True,
        ),
        # truck.3mf with its 31 materials over the example's own floor.
        Lane(
            "board loader 3mf materials parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_3mf_materials_parity/scene.toml"],
            headless=True,
        ),
        # The three-coloured rect-area lighting — `light.rect`'s first board
        # (the round-157 "midori has no rect area light" note is stale).
        Lane(
            "board lights rectarealight parity",
            [python, "tools/board.py", "scenes/threejs/webgl_lights_rectarealight/scene.toml"],
            headless=True,
        ),
        # Lucy under the example's spotlight — the board `light.spot`'s new
        # `range` field unlocked.
        Lane(
            "board lights spotlight parity",
            [python, "tools/board.py", "scenes/threejs/webgl_lights_spotlight/scene.toml"],
            headless=True,
        ),
        # Six earth-textured cubes, three tinted and three not — a loader-result
        # board (round 175): the loaders are chrome, the result is the test.
        Lane(
            "board loader imagebitmap parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_imagebitmap/scene.toml"],
            headless=True,
        ),
        # 500,000 points coloured by their own position — and the three
        # findings a cloud this size showed (the lights trap, the unlit
        # PointsMaterial, vertex colours).
        Lane(
            "board buffergeometry points parity",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_points/scene.toml"],
            headless=True,
        ),
        # Two shadow-casting point lights inside a closed room — the board
        # that paid for the LOD origin, the BackSide carrier, shadow_cast and
        # the MASK cutoff.
        Lane(
            "board shadowmap pointlight parity",
            [python, "tools/board.py", "scenes/threejs/webgl_shadowmap_pointlight/scene.toml"],
            headless=True,
        ),
        # 1000 Suzanne heads in the normal material — the UV-less gate's
        # first clearance.
        Lane(
            "board instancing performance parity",
            [python, "tools/board.py", "scenes/threejs/webgl_instancing_performance/scene.toml"],
            headless=True,
        ),
        # 5000 flat triangles in per-vertex colours — and the lit-modes UV0
        # gate recorded through its specular gap.
        Lane(
            "board interactive buffergeometry parity",
            [python, "tools/board.py", "scenes/threejs/webgl_interactive_buffergeometry/scene.toml"],
            headless=True,
        ),
        # The NURBS family: a textured surface, its control lattice and two
        # seeded curves — lines and a Lambert mesh through one GLB.
        Lane(
            "board geometry nurbs parity",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_nurbs/scene.toml"],
            headless=True,
        ),
        # The orientation-transform tracker at its first frame: a normal-
        # coloured cone turned one step toward its target, in a wireframe shell.
        Lane(
            "board math orientation transform parity",
            [python, "tools/board.py", "scenes/threejs/webgl_math_orientation_transform/scene.toml"],
            headless=True,
        ),
        # Three MRI slices through an abdomen — MAD 0.129, the closest
        # agreement in the set; VolumeSlice quads are plain textured meshes.
        Lane(
            "board loader nrrd parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_nrrd/scene.toml"],
            headless=True,
        ),
        # Thirteen skinned MD2 ogres on a fogged grass field — directional
        # shadows, texture tiling, fog and the lights="scene" discipline.
        Lane(
            "board loader md2 control parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_md2_control/scene.toml"],
            headless=True,
        ),
        # The 3DBenchy G-code toolpath: green extrusion and red travel lines,
        # 129,288 vertices, lit pixels within 0.07% of the reference.
        Lane(
            "board loader gcode parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_gcode/scene.toml"],
            headless=True,
        ),
        # Five blue NURBS curves as LINE_STRIP — the board that the round-260
        # engine fix made possible (line primitives keep their material colour).
        Lane(
            "board loader fbx nurbs parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_fbx_nurbs/scene.toml"],
            headless=True,
        ),
        # 59,750 glTF POINTS as a point-cloud sculpture — refutes the recorded
        # "POINTS draw nothing" gap end to end (round 259).
        Lane(
            "board loader pcd parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_pcd/scene.toml"],
            headless=True,
        ),
        # Six Hilbert curves as LINE STRIP primitives — completes the line family
        # (mode 1 and mode 3 both render); its colour axis is an exporter limit.
        Lane(
            "board lines colors parity",
            [python, "tools/board.py", "scenes/threejs/webgl_lines_colors/scene.toml"],
            headless=True,
        ),
        # Indexed LINES primitives with vertexColors — the board that proves
        # midori draws glTF line geometry (round 257's refutation).
        Lane(
            "board buffergeometry lines indexed parity",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_lines_indexed/scene.toml"],
            headless=True,
        ),
        # The white gun under a hemisphere sky — the Lambert conversion spelling
        # out a parameterless MeshStandardMaterial (rough 1, metal 0).
        Lane(
            "board modifier edgesplit parity",
            [python, "tools/board.py", "scenes/threejs/webgl_modifier_edgesplit/scene.toml"],
            headless=True,
        ),
        # Two heads — one smooth, one simplified — the flat shading baked into
        # per-face normals before the export.
        Lane(
            "board modifier simplifier parity",
            [python, "tools/board.py", "scenes/threejs/webgl_modifier_simplifier/scene.toml"],
            headless=True,
        ),
        # The flamingo under a hemisphere light, compared BELOW THE HORIZON: the
        # example's sky is a gradient dome midori cannot draw (a recorded gap).
        Lane(
            "board lights hemisphere parity",
            [python, "tools/board.py", "scenes/threejs/webgl_lights_hemisphere/scene.toml"],
            headless=True,
        ),
        # Michelle at her bind pose — the ninth pose board; the TSL is in the
        # example's renderer, not the model. Light and exposure both derived.
        Lane(
            "board tsl skinning pose parity",
            [python, "tools/board.py", "scenes/threejs/webgl_tsl_skinning/scene.toml"],
            headless=True,
        ),
        # The samba dancer at its bind pose — the eighth pose board; the scene
        # document says how far the shadows reach (900, not the 100 m default).
        Lane(
            "board loader fbx pose parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_fbx/scene.toml"],
            headless=True,
        ),
        # The extruded GrannyKnot — the census's `wireframe` tag is an overlay
        # mesh, not a wireframe body; the tube renders and the overlay is the
        # recorded gap.
        Lane(
            "board geometry extrude splines parity",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_extrude_splines/scene.toml"],
            headless=True,
        ),
        # The stormtrooper at its bind pose — the seventh pose board, a skinned
        # Collada rendered whole.
        Lane(
            "board loader collada skinning pose parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_collada_skinning/scene.toml"],
            headless=True,
        ),
        # The horse at its base shape — the sixth pose board, a 15-target morph
        # model rendered whole.
        Lane(
            "board morphtargets horse pose parity",
            [python, "tools/board.py", "scenes/threejs/webgl_morphtargets_horse/scene.toml"],
            headless=True,
        ),
        # The morph sphere under two point lights 140 units out — the board
        # that earned `light.point` a `range` field.
        Lane(
            "board morphtargets sphere parity",
            [python, "tools/board.py", "scenes/threejs/webgl_morphtargets_sphere/scene.toml"],
            headless=True,
        ),
        # The second POSE board: three skinned soldiers at the first frame of
        # their clips (the skin is carried; only playback is missing).
        Lane(
            "board animation multiple pose parity",
            [python, "tools/board.py", "scenes/threejs/webgl_animation_multiple_parity/scene.toml"],
            headless=True,
        ),
        # The base pose of the morph-target example: midori draws the base shape
        # (round 221 established that skinning/morph attributes are not gaps).
        Lane(
            "board morphtargets base parity",
            [python, "tools/board.py", "scenes/threejs/webgl_morphtargets_parity/scene.toml"],
            headless=True,
        ),
        # The thirteenth LOADER-RESULT parity board: the awaited DamagedHelmet in
        # the example's own equirect environment — the default glTF model.
        Lane(
            "board loader gltf parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_gltf/scene.toml"],
            headless=True,
        ),
        # The twelfth LOADER-RESULT parity board: the awaited Box.kmz (a zipped
        # Collada), with the GridHelper's absence recorded.
        Lane(
            "board loader kmz parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_kmz_parity/scene.toml"],
            headless=True,
        ),
        # The eleventh LOADER-RESULT parity board: the awaited monu10.vox, a
        # vertex-coloured monument — the cleanest of the family at 0.998.
        Lane(
            "board loader vox parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_vox_parity/scene.toml"],
            headless=True,
        ),
        # The tenth LOADER-RESULT parity board: the awaited rook.amf, a Z-up
        # scene expressed in Y-up, with the GridHelper's absence recorded.
        Lane(
            "board loader amf parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_amf_parity/scene.toml"],
            headless=True,
        ),
        # The ninth LOADER-RESULT parity board: the awaited portalgun.3ds with
        # its textures and the example's normal map, exported as one GLB.
        Lane(
            "board loader 3ds parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_3ds_parity/scene.toml"],
            headless=True,
        ),
        # The eighth LOADER-RESULT parity board: the awaited elf.dae with its
        # four textures, exported as one GLB.
        Lane(
            "board loader collada parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_collada_parity/scene.toml"],
            headless=True,
        ),
        # The seventh LOADER-RESULT parity board: the awaited caffeine.pdb
        # built into per-atom spheres and bond boxes — the best of the family.
        Lane(
            "board loader pdb parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_pdb_parity/scene.toml"],
            headless=True,
        ),
        # The fourth LOADER-RESULT parity board: the awaited TGA textures,
        # exported with the textures embedded, at the recorded Phong-brightness gap.
        Lane(
            "board loader tga parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_texture_tga_parity/scene.toml"],
            headless=True,
        ),
        # The third LOADER-RESULT parity board: the awaited dolphins +
        # Lucy100k PLY loads, flat-shaded, exported as one GLB.
        Lane(
            "board loader ply parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_ply_parity/scene.toml"],
            headless=True,
        ),
        # The second LOADER-RESULT parity board: the awaited male02.obj +
        # MTL export, textures embedded, rendered as a single native node.
        Lane(
            "board loader obj parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_obj_parity/scene.toml"],
            headless=True,
        ),
        # The first LOADER-RESULT parity board (the user's round-175 ruling):
        # four awaited STL loads exported as one GLB and rendered by midori.
        Lane(
            "board loader stl parity",
            [python, "tools/board.py", "scenes/threejs/webgl_loader_stl_parity/scene.toml"],
            headless=True,
        ),
        # The physical-lights ANIMATION frame: the bulb descended to
        # y = 1.6552, the lit room moving with it.
        Lane(
            "board lights physical animation",
            [python, "tools/board.py", "scenes/threejs/webgl_lights_physical_animation/scene.toml"],
            headless=True,
        ),
        # The uint ANIMATION frame: the uint-indexed mesh after one second of
        # tumble, at the static board's own gate level.
        Lane(
            "board buffergeometry uint animation",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_uint_animation/scene.toml"],
            headless=True,
        ),
        # The attributes-none ANIMATION frame: the noise-triangle cloud after
        # one second of rotation.
        Lane(
            "board attributes none animation",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_attributes_none_animation/scene.toml"],
            headless=True,
        ),
        # The buffergeometry ANIMATION frame: the wave cube after one second
        # of tumble, at the static board's own gate level.
        Lane(
            "board buffergeometry animation",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_animation/scene.toml"],
            headless=True,
        ),
        # The ascii ANIMATION frame: the sphere floated and spun to the
        # timer = 1000 ms pose over the ground.
        Lane(
            "board effects ascii animation",
            [python, "tools/board.py", "scenes/threejs/webgl_effects_ascii_animation/scene.toml"],
            headless=True,
        ),
        # The OBB ANIMATION frame: the seeded cluster after one second of
        # spin — tighter than the static board's own gate.
        Lane(
            "board math obb animation",
            [python, "tools/board.py", "scenes/threejs/webgl_math_obb_animation/scene.toml"],
            headless=True,
        ),
        # The VSM ANIMATION frame: the whole scene exported after one second
        # of knot spin (rotation (0.25, 0.5)).
        Lane(
            "board shadowmap vsm animation",
            [python, "tools/board.py", "scenes/threejs/webgl_shadowmap_vsm_animation/scene.toml"],
            headless=True,
        ),
        # The clipping ANIMATION frame: the knot spun and scaled to the
        # timer = 1.0 pose, under the same material clipping plane.
        Lane(
            "board clipping animation",
            [python, "tools/board.py", "scenes/threejs/webgl_clipping_animation/scene.toml"],
            headless=True,
        ),
        # The pcss ANIMATION frame: the whole scene exported at timer = 1.0 —
        # the split-node variant lost the shadows (rounds 158-159).
        Lane(
            "board shadowmap pcss animation",
            [python, "tools/board.py", "scenes/threejs/webgl_shadowmap_pcss_animation/scene.toml"],
            headless=True,
        ),
        # The catalogue's ANIMATION frame: the whole scene exported at
        # timer = 1.5 (camera pose and per-mesh rotations baked into the GLB).
        Lane(
            "board geometries animation",
            [python, "tools/board.py", "scenes/threejs/webgl_geometries_animation/scene.toml"],
            headless=True,
        ),
        # The Preetham sky: the atmosphere shader ported term by term and baked
        # into an equirect image — the GLSL is not what this pins.
        Lane(
            "board shaders sky",
            [python, "tools/board.py", "scenes/threejs/webgl_shaders_sky/scene.toml"],
            headless=True,
        ),
        # The three-texture triangle cloud: the integer attribute's selection
        # pre-baked into an atlas UV — the attribute itself is not pinned.
        Lane(
            "board buffergeometry attributes integer",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_attributes_integer/scene.toml"],
            headless=True,
        ),
        # The flat-shaded sphere over its plane (the scene under the ASCII
        # effect): flat shading by geometry explosion, the camera unrotated.
        Lane(
            "board effects ascii scene",
            [python, "tools/board.py", "scenes/threejs/webgl_effects_ascii/scene.toml"],
            headless=True,
        ),
        # The head MRI slice: layer 55 of the volume replayed through a GLB
        # texture — the sampler2DArray is not what this pins (board header).
        Lane(
            "board texture2darray",
            [python, "tools/board.py", "scenes/threejs/webgl_texture2darray/scene.toml"],
            headless=True,
        ),
        # The fogged terrain (the raycast twin without the cone): exponential
        # fog over the seeded Perlin heightfield, unlit.
        Lane(
            "board terrain",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_terrain/scene.toml"],
            headless=True,
        ),
        # The attribute-less cloud: the hash chain replayed bit-exactly in
        # Python — the GLSL itself is not what this pins (recorded on its board).
        Lane(
            "board buffergeometry attributes none",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_attributes_none/scene.toml"],
            headless=True,
        ),
        # The UBO cloud: 200 meshes through standard Phong materials — the
        # shader itself is not what this pins (recorded on its board).
        Lane(
            "board ubo",
            [python, "tools/board.py", "scenes/threejs/webgl_ubo/scene.toml"],
            headless=True,
        ),
        # The crate cloud: 5000 nodes sharing one mesh. It is the heaviest
        # board in the set (9+ minutes on llvmpipe), so its lane raises the
        # per-frame timeout instead of failing on the default.
        # The fogged terrain: the Perlin heightfield (seeded z) rebuilt from
        # the example's own atlas, the example's own OrbitControls framing.
        Lane(
            "board terrain raycast",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_terrain_raycast/scene.toml"],
            headless=True,
        ),
        # The instancing lattice: 1000 nodes sharing one mesh (midori's
        # software form of InstancedMesh), white on white.
        Lane(
            "board instancing raycast",
            [python, "tools/board.py", "scenes/threejs/webgl_instancing_raycast/scene.toml"],
            headless=True,
        ),
        # The OBB box field: 100 seeded boxes with their XYZ-euler rotations;
        # the wireframe hitbox is absent on both sides (it needs the loop).
        Lane(
            "board math obb",
            [python, "tools/board.py", "scenes/threejs/webgl_math_obb/scene.toml"],
            headless=True,
        ),
        # The three ringed polyhedra: vertex colours, Phong, and the
        # overlay line ring (the wireframe capability's second form).
        Lane(
            "board geometry colors",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_colors/scene.toml"],
            headless=True,
        ),
        # The custom blend-factor grid: three.js folds each plane through its
        # own (src, dst) pair; midori has only normal blending — the gap is on
        # the board, with bounds that say so.
        Lane(
            "board materials blending custom",
            [python, "tools/board.py", "scenes/threejs/webgl_materials_blending_custom/scene.toml"],
            headless=True,
        ),
        # The five blend modes: three.js draws five distinct columns, midori
        # draws them all with normal blending — the gap is on the board.
        Lane(
            "board materials blending",
            [python, "tools/board.py", "scenes/threejs/webgl_materials_blending/scene.toml"],
            headless=True,
        ),
        # The 500k opaque triangles, rebuilt from the example's own seeded
        # buffers (int16 normals, uint8 colours, no indices); the Phong-vs-PBR
        # brightness offset is recorded on its board.
        Lane(
            "board buffergeometry uint",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_uint/scene.toml"],
            headless=True,
        ),
        # The 160k transparent triangles, rebuilt from the example's own
        # seeded buffers; the blending gap is recorded on its board.
        Lane(
            "board buffergeometry",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry/scene.toml"],
            headless=True,
        ),
        # The voxel painter's initial state: the transparent red roll-over
        # cursor over the grid, the blending gap recorded on its board.
        Lane(
            "board voxelpainter",
            [python, "tools/board.py", "scenes/threejs/webgl_interactive_voxelpainter/scene.toml"],
            headless=True,
        ),
        Lane(
            "board geometry minecraft",
            [python, "tools/board.py", "scenes/threejs/webgl_geometry_minecraft/scene.toml"],
            headless=True,
        ),
        Lane(
            "board clipping intersection",
            [python, "tools/board.py", "scenes/threejs/webgl_clipping_intersection/scene.toml"],
            headless=True,
        ),
        Lane(
            "board clipping",
            [python, "tools/board.py", "scenes/threejs/webgl_clipping/scene.toml"],
            headless=True,
        ),
        Lane(
            "board lightprobe",
            [python, "tools/board.py", "scenes/threejs/webgl_lightprobe/scene.toml"],
            headless=True,
        ),
        Lane(
            "board lights spotlights",
            [python, "tools/board.py", "scenes/threejs/webgl_lights_spotlights/scene.toml"],
            headless=True,
        ),
        Lane(
            "board texture canvas",
            [python, "tools/board.py", "scenes/threejs/webgl_materials_texture_canvas/scene.toml"],
            headless=True,
        ),
        Lane(
            "board texture partialupdate",
            [python, "tools/board.py", "scenes/threejs/webgl_materials_texture_partialupdate/scene.toml"],
            headless=True,
        ),
        Lane(
            "board three cubes phong",
            [python, "tools/board.py", "scenes/threejs/webgl_interactive_cubes_phong/scene.toml"],
            headless=True,
        ),
        Lane(
            "board three cubes ortho",
            [python, "tools/board.py", "scenes/threejs/webgl_interactive_cubes_ortho/scene.toml"],
            headless=True,
        ),
        Lane(
            "board three cubes hover",
            [python, "tools/board.py", "scenes/threejs/webgl_interactive_cubes/scene.toml"],
            headless=True,
        ),
        # The shortcut is real only if the plugin says so, and so is its
        # refusal. No pixel distinguishes the two paths (StandardMaterial
        # draws the same picture), so both lanes read the one-shot log line.
        #   taken:   the three.js cube — unlit + OPAQUE + textured — converts.
        #   refused: scenes/bench/lit-crate.toml is that same glb with only
        #            KHR_materials_unlit removed (tools/make_lit_glb.py) and
        #            `native = true`, so the mesh reaches `from_standard`
        #            with every other clause satisfied and is turned away for
        #            being lit. (bench/two would be vacuous here: its models
        #            carry a tint and never reach the judge.)
        # Default frame count stays: these scenes only settle well after
        # frame ~50-70 on llvmpipe.
        Lane(
            "basic path taken",
            [python, "tools/profile.py", "scenes/threejs/webgl_geometry_cube/scene.toml", "--basic-path", "expect"],
            headless=True,
        ),
        Lane(
            "basic path refused",
            [python, "tools/profile.py", "scenes/bench/lit-crate.toml", "--basic-path", "forbid"],
            headless=True,
        ),
        Lane(
            "session (modern)",
            [python, "tools/mcp_session.py", "scenes/mcp/stage.session.toml"],
        ),
        Lane(
            "session (legacy)",
            [python, "tools/mcp_session.py", "scenes/mcp/stage.legacy.session.toml"],
        ),
        # A static still covers mount; this live edit covers the other branch.
        Lane(
            "session (light refresh)",
            [python, "tools/mcp_session.py", "scenes/light/rig-refresh.session.toml"],
        ),
        Lane(
            "shot over the wire",
            [python, "tools/mcp_shot.py"],
        ),
        Lane("a/v 30 s", [python, "tools/av_sync.py", "scenes/av/timeline.av.toml"]),
        Lane("a/v buses", [python, "tools/av_sync.py", "scenes/av/mixed.av.toml"]),
        # M0's "ten minutes and it has not drifted" — a measurement taken once by
        # hand until this lane existed. It costs 21 s: the mix is offline.
        Lane("a/v ten minutes", [python, "tools/av_sync.py", "scenes/av/long.av.toml"]),
        Lane(
            "still eight views",
            [python, "tools/still.py", "scenes/bench/two.views.toml", "--headless"],
            headless=True,
        ),
        Lane("film", [python, "tools/film.py", "scenes/anim/sway.toml"]),
        # M1's profiler lane: per-frame statistics and a p99 that can be read off
        # them. It was a recipe and not a check, which is how a lane stops being
        # run without anyone deciding to stop running it.
        Lane("profile", [python, "tools/profile.py", "scenes/bench/two.toml"]),
        Lane("profile gpu sync", [python, "tools/profile.py", "scenes/bench/two.toml", "--gpu-sync"]),
        # M1's "a panel a person can use" had exactly one piece of evidence: a
        # screenshot taken by hand for the report. Now a lane drives the real
        # editor twice and checks that its own chrome does not move when a value
        # does, and that the edit reaches both the fields and the view.
        Lane("editor", [python, "tools/editor.py", "scenes/bench/two.toml"]),
        # M1's hundred-thousand-particle line, measured rather than remembered:
        # asked for 100,000 under a 12 ms budget, the field comes down and the
        # run finishes.
        Lane("particles 100k", [python, "tools/particles.py"]),
        Lane(
            "frames",
            # Absolute paths on purpose: a leak detector that needs the tree's
            # path in argv cannot see a process the lane started with relative
            # ones. (A delta review sampled the live ps rows and found exactly
            # that — four lanes' leaks invisible.)
            cargo + [
                "frames",
                str(ROOT / "scenes/anim/sway.toml"),
                "--out",
                str(ROOT / "target/frames"),
                "--seconds", "1", "--fps", "6",
            ],
            headless=True,
        ),
        Lane(
            "determinism",
            [python, "tools/determinism.py", "scenes/physics/fall.toml", "--steps", "10000"],
        ),
        Lane("cas 32", [python, "tools/cas.py", "scenes/mcp/stage.toml", "--clients", "32"]),
        Lane("reload", [python, "tools/reload.py", "scenes/bench/two.toml"]),
        Lane(
            "pack",
            # Built by `pack_commands`, so that the selftest's spaced-root check
            # exercises the code this lane actually runs.
            ["bash", "-c", " && ".join(pack_commands(ROOT))],
            headless=True,
        ),
        Lane(
            # The importer says which files have to be beside the scene; the
            # lane puts them there — a known-good tiny glb under each name — and
            # then validates, which is the check that the generated document is
            # one the engine accepts.
            "chest importer",
            ["bash", "-c", " && ".join(chest_commands(ROOT))],
        ),
        # `midori plugins` is the face a caller sees before any scene: the
        # listing has to show every bundled plugin and every kind it owns, or a
        # scene that names a kind is naming something the caller was never told
        # about.
        # `midori plugins` must say what the official set is — the count and
        # every kind, the light kinds included. (The lane used to be a shell
        # pipeline whose `grep -q "7 plugin(s)"` went false the day the eighth
        # plugin arrived, while the loop after it read a pipe that grep had
        # already drained: it could not fail, and reported ✓ through a change
        # it was there to cover. Found by the corridor review.)
        Lane("plugins", [python, "tools/verify.py", "--plugins-lane"]),
        # The GPU compute probe, run here on the software rasteriser: every
        # tier must agree with the CPU, and the reports from the machine with
        # the real GPU must be the shape the probe writes. The projection is
        # the pair; this lane guards both halves (tools/compute.py).
        Lane("gpu compute", [python, "tools/compute.py"]),
        Lane(
            "wasm",
            [
                "cargo",
                "check",
                "--offline",
                "-p",
                "midori-engine",
                "-p",
                "midori-mcp",
                "-p",
                "midori-audio",
                "-p",
                "midori-plugin-shape",
                "--target",
                "wasm32-unknown-unknown",
            ],
        ),
        Lane(
            "board interleaved instancing",
            [python, "tools/board.py", "scenes/threejs/webgl_buffergeometry_instancing_interleaved/scene.toml", "--timeout", "1500"],
            headless=True,
        ),
        # The browser lanes: the real component, in a real browser, through the
        # packaged dist (`target/web`) and shirabe. The component fetches its
        # scene under the fixed `cube.toml`, so each lane serves one of the
        # documents the packager copied into the dist under that name and
        # judges what the canvas published. The expectations are what the glb
        # behind each scene carries — read off the file, not guessed:
        #   cube.toml         -> cube.glb:    no texture, no skin, no clip
        #   cube-texture.toml -> texture.glb: an 8x8 embedded PNG; the lit
        #                     purple cube reads 128,32,127 at the centre (the
        #                     1x1 white fallback reads 148,148,148 and clears
        #                     the light threshold too, so the centre is pinned)
        #   cube-skin.toml    -> skin.glb:    two joints, no clip
        #   clip-skin.toml    -> clip.glb:    two joints, clip `slide` whose
        #                     translation channel slides arm-b +2 in x over 2 s
        Lane(
            "web cube",
            [
                python, "tools/web_probe.py", "--dist", WEB_DIST,
                "--expect-texture", "none",
                "--expect-joints", "0",
                "--expect-clip", "-",
            ],
            needs=("web-dist", "shirabe"),
        ),
        Lane(
            "web texture",
            [
                python, "tools/web_probe.py", "--dist", WEB_DIST,
                "--scene", "cube-texture.toml",
                "--expect-texture", "8x8",
                "--expect-centre", "128,32,127",
            ],
            needs=("web-dist", "shirabe"),
        ),
        Lane(
            "web skin",
            [
                python, "tools/web_probe.py", "--dist", WEB_DIST,
                "--scene", "cube-skin.toml",
                "--expect-joints", "2",
            ],
            needs=("web-dist", "shirabe"),
        ),
        Lane(
            "web clip",
            [
                python, "tools/web_probe.py", "--dist", WEB_DIST,
                "--scene", "clip-skin.toml",
                "--expect-clip", "slide",
                "--expect-joints", "2",
                "--expect-pose", "moves",
            ],
            needs=("web-dist", "shirabe"),
        ),
    ]
    return found


# Whitespace-tolerant on purpose: the counts are what matter, and a format
# wobble in a lane's print must not silently re-open the hole where `10 failed`
# passed because it contains `0 failed`.
PASSED_FAILED = re.compile(r"(\d+)\s*passed\s*,\s*(\d+)\s*failed")
# The same tolerance as PASSED_FAILED — it was given `\s+` while its sibling got
# `\s*`, and a lane that wobbled its format to `13of 15 checks hold` passed.
CHECKS_HOLD = re.compile(r"(\d+)\s*of\s*(\d+)\s*checks hold")


# What `midori plugins` must say: how many official plugins there are, and
# every kind they own — by kind, not by plugin, because a kind is what a scene
# names. A new plugin or kind updates both, and the lane goes red until it does.
PLUGIN_COUNT = "8 plugin(s)"
PLUGIN_KINDS = (
    "anim.fsm", "anim.morph", "anim.track", "anim.vector", "anim.rotation",
    "light.ambient", "light.directional", "light.environment", "light.headlight", "light.hemisphere", "light.point", "light.rect", "light.spot",
    "model.gltf", "particles.field",
    "physics.body", "physics.world", "shape.rect",
    "sound.bus", "sound.wav", "ui.node", "ui.text",
)
# Which plugin owns each kind: a kind listed under another plugin's name is
# not the listing it claims to be.
PLUGIN_OF = {
    "anim.fsm": "midori-anim", "anim.morph": "midori-anim", "anim.track": "midori-anim", "anim.vector": "midori-anim", "anim.rotation": "midori-anim",
    "light.ambient": "midori-light", "light.directional": "midori-light",
    "light.environment": "midori-light",
    "light.headlight": "midori-light",
    "light.hemisphere": "midori-light",
    "light.point": "midori-light",
    "light.spot": "midori-light",
    "light.rect": "midori-light",
    "model.gltf": "midori-model", "particles.field": "midori-particles",
    "physics.body": "midori-physics", "physics.world": "midori-physics",
    "shape.rect": "midori-shape", "sound.bus": "midori-sound", "sound.wav": "midori-sound",
    "ui.node": "midori-ui", "ui.text": "midori-ui",
}


def plugins_issue(text: str) -> str | None:
    """Why the output of `midori plugins` is not the official set, or `None`.

    The first line is the count; every line after it is one kind, named at the
    start of the line. Anything else — a stale count, a kind gone, a kind this
    list has not heard of, output cut short — is named, never passed over.
    """
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if not lines:
        return "said nothing"
    if lines[0] != PLUGIN_COUNT:
        return f"the first line is `{lines[0]}`, not `{PLUGIN_COUNT}`"
    if PLUGIN_COUNT in lines[1:]:
        return "the count is printed again among the kinds"
    listed = [line.split()[0] for line in lines[1:]]
    for kind in PLUGIN_KINDS:
        if kind not in listed:
            return f"the manifest no longer names {kind}"
    extra = sorted(set(listed) - set(PLUGIN_KINDS))
    if extra:
        return f"kind(s) this list has not heard of: {', '.join(extra)}"
    if len(listed) != len(PLUGIN_KINDS):
        return f"{len(listed)} kind lines, not {len(PLUGIN_KINDS)} (a kind listed twice?)"
    for line in lines[1:]:
        words = line.split()
        if len(words) < 2 or words[1] != PLUGIN_OF[words[0]]:
            owner = words[1] if len(words) > 1 else "nobody"
            return f"{words[0]} is listed under {owner}, not {PLUGIN_OF[words[0]]}"
    return None


def plugins_lane() -> int:
    """Runs `midori plugins` with the real binary and judges what it says."""
    cargo = ["cargo", "run", "--quiet", "--offline", "--locked", "--package", "midori-cli", "--", "plugins"]
    done = subprocess.run(cargo, cwd=ROOT, capture_output=True, text=True)
    if done.returncode != 0:
        print(f"plugins: `midori plugins` exited with {done.returncode}", file=sys.stderr)
        return EXIT_FAILED
    issue = plugins_issue(done.stdout)
    if issue is not None:
        print(f"plugins: {issue}", file=sys.stderr)
        return EXIT_FAILED
    print(f"plugins: {PLUGIN_COUNT}, {len(PLUGIN_KINDS)} kinds, all listed")
    return EXIT_OK


def verdict(returncode: int, err_text: str | None, out_text: str | None) -> tuple[bool, str]:
    """Whether a lane passed, and the line worth quoting.

    The exit code is the contract, and it is not the only evidence: a tool that
    prints `1 failed` and exits 0 has failed, and an earlier version of this
    check — a substring test — was itself fooled by `10 failed`, which *contains*
    `0 failed`. The counts are parsed. Lines that merely mention `failed` without
    a count, or a path that happens to contain the words, are not.
    """
    lines = [
        line
        for line in ((err_text or "") + "\n" + (out_text or "")).splitlines()
        if line.strip()
    ]
    # A lane that says nothing at all has not said it passed. Every lane this
    # runner starts prints something — a summary, or cargo's `Finished` — so
    # silence plus exit 0 is a wrapper that swallowed the verdict.
    if not lines:
        return False, "the lane said nothing at all"
    complaints = [line.strip() for line in lines if line.lstrip().startswith("✗")]
    # A bare failure count is a failure even without the "passed" half of the
    # sentence — `17 failed`, `3 checks failed` — but `0 failed` is not, and
    # neither is a path like `run failed (1).png`, which has no digit before the
    # word. And `end_tree`'s own warning (a process group that survived every
    # KILL) must fail the lane: its docstring says a lane that cannot end what
    # it started must not look clean, and the two-sample ps net cannot see it.
    for line in lines:
        # `17 failed`, and the "N checks failed" phrasing some summaries use —
        # both with the digit captured, so quiet stay: `0 failed`; a path like
        # `run failed (1).png` (no digit before the word); and hyphenated
        # shapes on either side — `frame-17 failed-recovery.png` — where the
        # count or the word is glued to its own compound (a lookbehind before
        # the digit and a lookahead after the word refuse both).
        counted = list(re.finditer(r"(?<![\w-])(\d+)\s*failed(?![\w-])", line)) or list(
            re.finditer(r"(?<![\w-])(\d+)\s+checks?\s+failed(?![\w-])", line)
        )
        for count in counted:
            if int(count.group(1)) != 0:
                complaints.append(line.strip())
                break
        if line.lstrip().startswith("end_tree:"):
            complaints.append(line.strip())
    for line in lines:
        counts = PASSED_FAILED.search(line)
        if counts:
            done, failed = int(counts.group(1)), int(counts.group(2))
            # Zero checks is not a pass: `0 passed, 0 failed` is a lane that ran
            # nothing and called it success.
            if failed != 0 or done == 0:
                complaints.append(line.strip())
            continue
        holds = CHECKS_HOLD.search(line)
        if holds:
            held, total = int(holds.group(1)), int(holds.group(2))
            # Zero checks held and zero total is the same "ran nothing" as
            # `0 passed, 0 failed`.
            if held != total or total == 0:
                complaints.append(line.strip())
    if returncode != 0 or complaints:
        shown = complaints or lines[-3:]
        return False, " / ".join(shown)[:200]
    good = [
        line.strip()
        for line in lines
        if line.lstrip().startswith("✓")
        or (
            PASSED_FAILED.search(line)
            and int(PASSED_FAILED.search(line).group(2)) == 0
            and int(PASSED_FAILED.search(line).group(1)) > 0
        )
        or CHECKS_HOLD.search(line)
    ]
    said = good[-1] if good else (lines[-1].strip() if lines else "")
    return True, said


def choose(all_lanes: list["Lane"], only: str | None) -> list["Lane"]:
    """The lanes a `--only` names: the whole list, one exact name, or a group."""
    if only is None:
        return list(all_lanes)
    return [
        lane
        for lane in all_lanes
        if lane.name == only or lane.name.startswith(only + " ")
    ]


def list_lines(all_lanes: list["Lane"], reason_of=None) -> list[str]:
    """The `--list` output: every lane once, with its skip reason when it has one.

    Split from `main` so the selftest drives the real formatting: a lane that
    cannot run on this machine has to read `<name>  SKIPPED: <reason>` in the
    listing, never silently disappear from it.
    """
    if reason_of is None:
        reason_of = skip_reason
    lines = []
    for lane in all_lanes:
        reason = reason_of(lane)
        lines.append(lane.name if reason is None else f"{lane.name}  SKIPPED: {reason}")
    return lines


def target_dir() -> str:
    """The target directory this tree's builds go to."""
    return marker_of() or str(ROOT / "target")


# The tree's roots, overridable so the selftest can exercise a checkout whose
# path contains a space — the shape where `ps` splits the binary field and the
# sensor has to reassemble it. Production never touches these.
class support:  # noqa: N801 - a namespace, read like a constant
    """Where the tree is, as the leak sensor sees it."""

    marker: str | None = None
    _root: Path | None = None

    @classmethod
    def root(cls) -> Path:
        return cls._root or ROOT


def marker_of() -> str:
    """The marker `leftovers_from` re-splits a row on (the target directory)."""
    if support.marker:
        return support.marker
    return os.environ.get("CARGO_TARGET_DIR") or str(ROOT / "target")


# What the previous sample saw, for the two-sample rule in `leftovers`.
_SEEN_ORPHANS: set[str] = set()


def orphan_display(binary: str, args: str) -> bool:
    """Whether an `Xvfb` row is a display nobody owns any more.

    Its `-auth` file lives in a directory `xvfb-run` deletes on the way out, so
    a display whose auth directory is gone has lost its wrapper — a fact about
    the display, not about which pid reaped it (an earlier version of this check
    hardcoded this host's subreaper pid, and said nothing on any other machine).

    Judged on the **binary field too**. A `ps` row splits as pid, ppid, binary,
    argv[1:] — an earlier version of this predicate was fed the arguments alone,
    which never start with `Xvfb`, so it never fired on the one thing it exists
    to see, while a selftest fed it whole command lines and called it covered.
    Found by a delta review that ran a real display, deleted its auth directory
    out from under it, and watched this tool say "nothing was left running".

    Known cost, accepted: on a shared host, a tmp-cleaner deleting a long-lived
    foreign display's auth directory makes it look exactly like an orphan, and
    verify fails. That is the conservative direction — a shared host *should*
    be checked by hand before its lanes are trusted.
    """
    if binary.rsplit("/", 1)[-1] != "Xvfb" or "-auth" not in args:
        return False
    # An auth path can contain a space (a `ps` row then shows it as several
    # tokens), and a row can end right at `-auth`. Both candidates are judged:
    # if any plausible location still exists, the wrapper may be alive.
    after = args.split("-auth", 1)[1].strip()
    tokens = [token for token in after.split() if not token.startswith("-")]
    if not tokens:
        # `-auth` with nothing after it names no location; nothing here says the
        # wrapper cleaned up, so the conservative answer is no.
        return False
    # The location is **reconstructed, not guessed from tokens**: the first
    # token of a spaced path (`/tmp/my` for `/tmp/my dir/Xauthority`) has a
    # parent that always exists, and judging tokens separately with `any` made
    # every spaced-path display an orphan — *including live ones*, which is a
    # false positive `verify` would exit red on. Rejoined, the real directory's
    # existence is the one fact judged.
    location = " ".join(tokens)
    return not Path(location).parent.is_dir()


# The subcommands these lanes start and which may outlive them. `run` was the
# only one for a while — which made a leaked `render`, `pack`, `frames` or
# `validate` invisible, and every one of those is a lane of ours.
# `--elements` is the compute probe's first word: `midori-compute` is a binary
# of this family with no subcommand, and a probe hung on a readback is a
# survivor the sensor must see — the gate reads argv[0]'s first *word*, which
# for the probe is a flag.
OUR_SUBCOMMANDS = {
    "run", "render", "validate", "frames", "profile", "pack", "edit", "physics", "play", "timebase",
    "--elements",
}


def ours(binary: str, args: str) -> bool:
    """Whether a process is one this tree's lanes started and must have ended.

    Four gates, each closing a hole an earlier version had:

    - **the binary is one of ours** — under this tree's target directory, and in
      the `midori` family (the plain binary, or cargo's hash-named
      `midori_cli-<hash>` copies: one of those leaked for nine hours on this
      host before anyone matched it). A bare `startswith("midori")` on any path
      once counted `/tmp/midori_evil` as long as its arguments looked right;
    - **it is a subcommand that can outlive its caller** — `render`, `pack`,
      `frames`, `validate` were invisible while only `run` was matched, and a
      Bevy first-frame hang is a documented defect class in this repository;
    - **it references this tree** — with a path boundary, so a sibling worktree
      `…/midori/dev2` is not matched by the `…/midori/dev` prefix;
    - **argv[0], not a mention** — a shell whose command line happens to *say*
      `midori run` is not a leaked server.
    """
    prefix = target_dir() + os.sep
    if not binary.startswith(prefix):
        return False
    family = binary.rsplit("/", 1)[-1]
    if not family.startswith("midori"):
        return False
    rest = args.lstrip()
    if rest.split(" ", 1)[0] not in OUR_SUBCOMMANDS:
        return False
    return f"{support.root()}{os.sep}" in args


def leftovers_from(listing: str, previous: set[str]) -> tuple[set[str], set[str]]:
    """Judges one sample of `ps` output against the previous one.

    Returns (survivors, current): what is present in **both** samples, and what
    this sample saw — the caller keeps `current` for the next round. This is the
    wiring, and it takes a string so the selftest can feed it rows shaped exactly
    like `ps` prints them: the last review found a sensor fed the wrong field and
    certified by a selftest that fed it a shape production never produces.
    """
    current: set[str] = set()
    for line in listing.splitlines()[1:]:
        parts = line.split(None, 3)
        if len(parts) < 4:
            continue
        pid, ppid, binary, args = parts
        # A tree whose own path contains a space splits `binary` in the middle:
        # the positional field is only a prefix, and the rest of the path sits at
        # the front of `args`. When the row mentions a target directory anywhere,
        # it is re-split on that marker instead of on whitespace — the row is
        # about one of our binaries, and the binary is the field that ends where
        # the marker begins. A row that needs no reassembly is unchanged.
        # (Measured by a delta review: on a spaced checkout, `ours()` saw none of
        # its own leaks.)
        marker = marker_of()
        if marker in line and not binary.startswith(marker):
            # A row under a spaced tree splits the binary field in the middle.
            # The binary is the run of the row that starts at the marker and
            # ends at the binary's own name — which is known: it ends with
            # `/midori`, or is cargo's `midori_cli-<hash>`. The name is the
            # **first** such run followed by a token boundary, never the last:
            # this repository's own canonical layout (`_worktree/midori/<slug>`)
            # puts `/midori` in every parent path AND in every scene path in the
            # arguments, so a search for the last occurrence lands in the
            # arguments and rebuilds garbage (measured by a delta review with a
            # real leaked process under exactly that layout: the sensor stayed
            # silent).
            at = line.index(marker)
            tail = line[at:]
            # The name is anchored on `/midori` (or `midori_cli-`), but WHICH
            # occurrence is decided by the mention gate below, not by a bare
            # first/last rule: a checkout whose own path contains a component
            # `midori <x>` (space directly after a `midori` component) puts a
            # boundary-terminated `/midori` in the *parent path* before the
            # binary's own name, and a first-hit rule there rebuilt the prefix
            # alone, failed the gate, and silently dropped a real leak. So every
            # boundary candidate is tried in order, and the first one that
            # extends the binary field `ps` already gave wins.
            candidate = None
            first = tail.find("/midori")
            while first != -1 and candidate is None:
                after = first + len("/midori")
                if after >= len(tail) or tail[after].isspace():
                    trial = tail[:after]
                    if trial.startswith(binary + " "):
                        candidate = trial
                first = tail.find("/midori", first + 1)
            if candidate is None:
                cli = tail.find("midori_cli-")
                if cli != -1:
                    name_end = cli + len("midori_cli-")
                    while name_end < len(tail) and not tail[name_end].isspace():
                        name_end += 1
                    trial = tail[:name_end]
                    if trial.startswith(binary + " "):
                        candidate = trial
            if candidate is not None:
                binary = candidate
                args = tail[len(candidate):].strip()
        if ours(binary, args) or orphan_display(binary, args):
            current.add(f"{pid} {args[:90]}")
    # Judged only when two samples agree. `xvfb-run` deletes the auth directory
    # *before* it kills the server, so for up to about a second a lane's own
    # display looks exactly like an orphan; one sample said so, two a second
    # apart do not. A real leak is present in both.
    return current & previous, current


def leftovers() -> list[str]:
    """Processes a lane started and did not end.

    A lane that leaves the binary it started is a lane that cannot be run twice:
    the next run finds its output directory busy, or two servers fight over one
    scene. Measured: four `midori run --watch` processes and a dozen `Xvfb`
    servers were still alive after their lanes said they had finished — the
    tools killed the wrapper they had started, not the tree under it.
    """
    try:
        listing = subprocess.run(
            ["ps", "-eo", "pid,ppid,args"], capture_output=True, text=True, timeout=20
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    survivors, current = leftovers_from(listing, _SEEN_ORPHANS)
    globals()["_SEEN_ORPHANS"] = current
    return sorted(survivors)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--only",
        help="run the lane with exactly this name, or a group like `still` (a name and a space)",
    )
    parser.add_argument("--timeout", type=int, default=1200, help="seconds one lane may take")
    parser.add_argument("--list", action="store_true", help="name the lanes and stop")
    parser.add_argument(
        "--plugins-lane",
        action="store_true",
        help="the `plugins` lane on its own: run `midori plugins` and judge what it says",
    )
    parser.add_argument(
        "--selftest", action="store_true", help="check this tool's own logic, then exit"
    )
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if args.plugins_lane:
        return plugins_lane()

    all_lanes = lanes()
    if args.list:
        # A dry run, not only a table of contents: a lane whose scene is archived
        # says so here, so the skip can be read without a 25-minute run.
        for line in list_lines(all_lanes):
            print(line)
        return EXIT_OK
    chosen = choose(all_lanes, args.only)
    if not chosen:
        print(
            f"verify: no lane matches `{args.only}`; `--list` names them",
            file=sys.stderr,
        )
        return EXIT_UNUSABLE
    for tool in ("cargo", "ffmpeg", "ffprobe"):
        if shutil.which(tool) is None:
            print(f"verify: no `{tool}` on the path", file=sys.stderr)
            return EXIT_FAILED

    started = time.monotonic()
    failed: list[Lane] = []
    skipped: list[Lane] = []
    for lane in chosen:
        reason = skip_reason(lane)
        if reason is not None:
            # Not a failure and not a silent drop: the lane names the document it
            # needs and the command that brings it back. Nothing was started, so
            # there is nothing to look for in `ps` either.
            print(f"~ {lane.name:<24}       SKIPPED  {reason}", file=sys.stderr)
            skipped.append(lane)
            continue
        ok, seconds, said = lane.run(args.timeout)
        mark = "✓" if ok else "✗"
        print(f"{mark} {lane.name:<24} {seconds:6.1f} s  {said[:110]}", file=sys.stderr)
        # Checked after every lane — failed ones too: an all-red run still has
        # to say what it left running. (An earlier version sampled only after
        # passing lanes and returned before the final sample, so a failing run
        # never sampled at all.)
        abandoned = leftovers()
        if abandoned:
            print(
                f"✗ still running after `{lane.name}`: {abandoned[0]}",
                file=sys.stderr,
            )
        if not ok:
            failed.append(lane)
    # A lane that failed inside the full run gets ONE re-run after the machine
    # has cooled, and only its second reading decides. The reason is measured,
    # not guessed: five boards (the tight-bound panorama, geometries,
    # raycaster, lights physical and the interleaved cloud) pass in isolation
    # three times in a row and fail inside a 25-minute run — the software
    # rasteriser drifts over a run that long, and the first readings of the
    # late lanes drift with it. A re-run that passes says the board is fine
    # and the run was hot; a re-run that fails again is a real red.
    recovered: list[Lane] = []
    if failed:
        for lane in failed:
            ok, seconds, said = lane.run(args.timeout)
            mark = "✓" if ok else "✗"
            print(
                f"{mark} {lane.name:<24} {seconds:6.1f} s  {said[:110]}  (the cool re-run decides)",
                file=sys.stderr,
            )
            if ok:
                recovered.append(lane)
    failed = [lane for lane in failed if lane not in recovered]
    total = time.monotonic() - started
    passed = len(chosen) - len(failed) - len(skipped)
    # The counts are the summary's whole job: a run over an archived corpus says
    # how many lanes passed, failed and ran nothing at all, instead of reading
    # "N of N lanes passed" over a corpus that is not here.
    print(
        f"verify: {passed} passed, {len(failed)} failed, {len(skipped)} skipped "
        f"of {len(chosen)} lanes in {total:.1f} s",
        file=sys.stderr,
    )
    # One more sample, after a pause longer than the teardown window the delta
    # review measured (a display outlives its wrapper by at most ~1.1 s) — and
    # on failing runs too, which an earlier version skipped entirely.
    time.sleep(1.5)
    abandoned = leftovers()
    leaks = bool(abandoned)
    for process in abandoned:
        print(f"✗ still running after the last lane: {process}", file=sys.stderr)
    if failed:
        for lane in failed:
            print(f"✗ {lane.name}", file=sys.stderr)
        return EXIT_FAILED
    if leaks:
        return EXIT_FAILED
    print("verify: nothing was left running", file=sys.stderr)
    return EXIT_OK


def selftest() -> int:
    """The checks the last delta review found unguarded: the verdict, the
    selection, and the leftovers predicates."""
    import tempfile
    from unittest import mock

    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # A failing lane has to reach `failed`, or the run reports "N of N lanes
    # passed" and exits 0 while a lane is red — the worst possible bug in the
    # gatekeeper. Measured: deleting the append left this selftest green.
    # The aggregation is one line inside the runner's loop; this pins the
    # invariant by reading the source, which is the only way to reach it
    # without running 32 real lanes from the selftest.
    # Only the production half counts: this assertion's own text contains the
    # string it looks for, so reading the whole file would make the pin satisfy
    # itself (the same self-satisfaction a film.py pin had — measured).
    production = Path(__file__).read_text(encoding="utf-8").split("def selftest(", 1)[0]
    expect(
        "if not ok:\n            failed.append(lane)" in production,
        "a lane that fails is recorded in `failed` (which decides the exit code)",
    )
    # The cool re-run: a lane that failed inside the full run is re-run once
    # after the machine has cooled, and only the second reading decides — the
    # software rasteriser drifts over a 25-minute run and five tight-bound
    # boards drifted past their bounds with it (measured, round 93). The pin
    # is the filter: the first reading stays in `failed` only if the re-run
    # failed too. Deleting the filter left this selftest green.
    expect(
        "failed = [lane for lane in failed if lane not in recovered]" in production,
        "the cool re-run filters the lanes it recovered from `failed`",
    )
    expect(
        "(the cool re-run decides)" in production,
        "the re-run's verdict is marked as the deciding one",
    )
    expect(len(lanes()) == 166, f"the registry has 166 real lanes, not {len(lanes())}")
    expect(any(lane.name == "profile gpu sync" for lane in lanes()), "GPU sync has a real lane")

    # Every lane-tool's complaints must reach a FAILURE RETURN, and the check
    # has to look *inside the branch*, not merely somewhere in `main`: a first
    # version accepted `if wrong: pass` because another `return EXIT_FAILED`
    # lived further down the same function. Four holes a delta review measured:
    #   - `if wrong: pass` passed;
    #   - a tool missing from a hand-written list passed (`check_still`, `verify`);
    #     the list is every `tools/*.py` with a `main()` now;
    #   - renaming the complaint variable emptied the "named" set and fell back
    #     to a weaker test;
    #   - a tool that returns `0` unconditionally passed.
    failure_returns = (
        "return EXIT_FAILED",
        "return EXIT_UNUSABLE",
        "return EXIT_RENDER_FAILED",
        "return EXIT_PREREQUISITE",
        "return refuse(",
        "return 1",
        "return 2",
        "return 3",
    )
    holder_names = ("wrong", "failures", "complaints", "failed", "problems", "issues")

    def branch_bodies(body: str, holders: tuple[str, ...]) -> list[str]:
        """The indented bodies of every `if`/`elif`/`while` whose condition
        names a holder, by indentation — no parsing library needed for a shape
        this regular."""
        found = []
        lines = body.split("\n")
        for index, line in enumerate(lines):
            stripped = line.lstrip()
            if not (stripped.startswith("if ") or stripped.startswith("elif ")):
                continue
            condition = stripped.split(":", 1)[0]
            if not any(re.search(rf"\b{word}\b", condition) for word in holders):
                continue
            indent = len(line) - len(stripped)
            block = []
            for follow in lines[index + 1:]:
                if not follow.strip():
                    block.append(follow)
                    continue
                if len(follow) - len(follow.lstrip()) <= indent:
                    break
                block.append(follow)
            found.append("\n".join(block))
        return found

    tools_with_main = sorted(
        path for path in (ROOT / "tools").glob("*.py")
        if "\ndef main(" in path.read_text(encoding="utf-8")
    )
    expect(len(tools_with_main) >= 13, f"the audit found {len(tools_with_main)} tools with a main()")
    for path in tools_with_main:
        name = path.stem
        text = path.read_text(encoding="utf-8")
        main_body = text.split("\ndef main(", 1)[1].split("\ndef ", 1)[0]
        holders = tuple(word for word in holder_names if re.search(rf"\b{word}\b", main_body))
        # The delegated helper's body counts too, and so does a *conditional
        # expression*: `return EXIT_FAILED if failed else 0` is a failure return
        # guarded by the complaint, and a first version of this audit missed it
        # (a delta review measured `check_still` returning 0 unconditionally and
        # the audit staying green).
        bodies = [main_body]
        for helper in ("run", "refuse", "report", "check"):
            bodies.extend(
                re.findall(
                    rf"\ndef {helper}\([^)]*\)[^:]*:\n(.*?)(?=\ndef |\Z)", text, re.S
                )
            )
        branch_fails = False
        for body in bodies:
            for word in holder_names:
                if not re.search(rf"\b{word}\b", body):
                    continue
                if any(
                    any(marker in block for marker in failure_returns)
                    for block in branch_bodies(body, (word,))
                ):
                    branch_fails = True
                # `return <failure> if <holder> else <anything>`
                for line in body.split("\n"):
                    stripped = line.strip()
                    if not stripped.startswith("return ") or " if " not in stripped:
                        continue
                    head, _, tail = stripped.partition(" if ")
                    condition = tail.split(" else ", 1)[0]
                    if re.search(rf"\b{word}\b", condition) and any(
                        marker.replace("return ", "") in head for marker in failure_returns
                    ):
                        branch_fails = True
        returns_holder = any(f"return {word}" in main_body for word in holders)
        # Does any body name a complaint variable at all? `check_still` keeps its
        # complaints in `run()`, not in `main()`, so a guard that only reads
        # `main` sees nothing and falls back to "main has some failure return" —
        # which `return EXIT_UNUSABLE` for a bad argument satisfies, while the
        # check itself returns 0 (a delta review measured exactly that).
        any_holder = bool(holders) or any(
            re.search(rf"\b{word}\b", body) for body in bodies for word in holder_names
        )
        # `return refuse("…")` — a helper whose *name* is the answer — is a
        # failure return with no complaint variable to guard it. Only valid when
        # no body keeps complaints at all.
        direct_failure = bool(
            re.search(r"\n +return (?:refuse|EXIT_FAILED|EXIT_UNUSABLE|EXIT_RENDER_FAILED)\b", main_body)
        ) and not any_holder
        expect(
            branch_fails or returns_holder or direct_failure,
            f"tools/{name}.py: a complaint reaches a failure return "
            f"(holders {list(holders)}) — "
            "a printed ✗ that returns success is a false green",
        )

    # The verdict parses counts instead of matching them. `10 failed` contains
    # `0 failed`, which is exactly how the first version passed a lane that had
    # failed ten checks.
    expect(verdict(0, "0 passed, 10 failed (/tmp/x.png)", "")[0] is False, "10 failed is a failure")
    expect(verdict(0, "0 passed, 100 failed (/tmp/x.png)", "")[0] is False, "100 failed too")
    expect(verdict(0, "3 passed, 1 failed (/tmp/x.png)", "")[0] is False, "1 failed is a failure")
    expect(verdict(0, "2 passed, 0 failed (/tmp/x.png)", "")[0] is True, "0 failed passes")
    expect(
        verdict(0, "wrote /tmp/run failed (1).png", "")[0] is True,
        "a path that mentions `failed` is not a failure",
    )
    expect(verdict(0, "av-sync: 15 of 15 checks hold", "")[0] is True, "all checks hold")
    expect(verdict(0, "av-sync: 13 of 15 checks hold", "")[0] is False, "2 of 15 do not hold")
    expect(verdict(0, "✗ something went wrong", "")[0] is False, "a ✗ line is a failure")
    expect(verdict(1, "0 failed", "")[0] is False, "a non-zero exit is a failure")
    # Whitespace tolerance, on BOTH regexes — the second was given `\s+` while
    # the first got `\s*`, and `13of 15` passed.
    expect(verdict(0, "3 passed,1 failed", "")[0] is False, "no space after the comma: still a failure")
    expect(verdict(0, "av: 13of 15 checks hold", "")[0] is False, "no space before of: still a failure")
    expect(verdict(0, "✗boom", "")[0] is False, "a ✗ with no space is a failure")
    # A lane that ran no checks has not passed anything.
    expect(verdict(0, "0 passed, 0 failed (/tmp/x.png)", "")[0] is False, "zero checks is not a pass")
    expect(verdict(0, "0 of 0 checks hold", "")[0] is False, "zero of zero is not a pass")
    # Silence plus exit 0 is a wrapper that swallowed the verdict.
    expect(verdict(0, "", "")[0] is False, "silence is not a pass")
    # A bare failure count is a failure even without the "passed" half — and
    # `0 failed` still is not, nor is a path with no digit before the word.
    expect(verdict(0, "17 failed", "")[0] is False, "17 failed is a failure")
    expect(verdict(0, "3 checks failed", "")[0] is False, "3 checks failed is a failure")
    expect(verdict(0, "wrote 0 failed things", "")[0] is True, "a zero count is not a failure")
    expect(
        verdict(0, "frame-17 failed-recovery.png was kept", "")[0] is True,
        "a filename with a hyphen-glued count is not a failure",
    )
    expect(verdict(0, "17 failed-recovery steps logged", "")[0] is True, "same, with steps")
    # end_tree's own warning must fail the lane: the ps net cannot see a
    # surviving group member, and the docstring says one must not look clean.
    expect(
        verdict(0, "end_tree: process group 4021 still had members after 20 s of KILL", "8 passed, 0 failed")[0]
        is False,
        "end_tree's warning is a failure",
    )
    ok, said = verdict(0, "", "8 passed, 0 failed (still.png)")
    expect(ok and "8 passed" in said, f"the verdict line is the one quoted: {said!r}")

    # The selection: a group prefix, one exact name, and no silent substring.
    fake = [Lane(f"still {stem}", ["true"]) for stem in ("hello", "two", "sway")] + [
        Lane("film", ["true"])
    ]
    expect(len(choose(fake, None)) == 4, "no --only is every lane")
    expect(len(choose(fake, "still")) == 3, "a group prefix is the group")
    expect([lane.name for lane in choose(fake, "still hello")] == ["still hello"], "an exact name")
    expect(choose(fake, "s") == [], "a bare substring selects nothing")

    # A lane whose scene document is gone is SKIPPED, naming the path and the
    # way back — not failed (the lane is fine, its corpus is archived) and not
    # dropped (a lane that quietly disappears guards nothing). The document is
    # read off the lane's own command, so there is no second list to drift.
    expect(
        scene_documents([sys.executable, "tools/still.py", "scenes/hello.toml"])
        == (ROOT / "scenes/hello.toml",),
        "a lane's scene is read off its own argv",
    )
    expect(
        scene_documents(
            ["bash", "-c", f"{sys.executable} tools/board.py scenes/threejs/x/scene.toml"]
        ) == (ROOT / "scenes/threejs/x/scene.toml",),
        "and off a shell chain handed to `bash -c`",
    )
    expect(
        scene_documents([sys.executable, "tools/still.py", "target/pack/scene.toml"]) == (),
        "an output path the lane writes is not a document it needs",
    )
    expect(
        skip_reason(Lane("still hello", [sys.executable, "tools/still.py", "scenes/hello.toml"]))
        is None,
        "a lane whose scene is here is not skipped",
    )
    reason = skip_reason(
        Lane("board archived", [sys.executable, "tools/board.py", "scenes/chest-real/corridor.toml"])
    )
    expect(
        reason is not None
        and "scenes/chest-real/corridor.toml" in reason
        and "tools/parity_corpus.py --restore" in reason,
        f"a lane whose scene is archived is skipped, naming the path and the way back: {reason}",
    )
    # In the registry itself, not only in a fixture. The assertion holds with the
    # corpus archived *and* with it restored — the point is that the skip
    # follows the document, so a restored corpus runs the lane instead of
    # skipping it (and the gate must not go red either way).
    chest_real = ROOT / "scenes/chest-real/corridor.toml"
    skipped_now = [lane for lane in lanes() if skip_reason(lane) is not None]
    expect(
        any(lane.name == "still corridor" for lane in skipped_now) == (not chest_real.is_file()),
        f"the chest-real still is skipped exactly when the board is not in the tree "
        f"(board there: {chest_real.is_file()}, skipped: {len(skipped_now)})",
    )
    expect(
        all(
            skip_reason(lane) is None
            for lane in lanes()
            if any("webgl_geometry_cube" in str(document) for document in lane.scenes)
        ),
        "the curated example that stayed is not skipped",
    )
    expect(len(skipped_now) < len(lanes()), "and the rest of the registry still runs")

    # The browser lanes: all four are registered, name the dist and shirabe as
    # their prerequisites, and skip with the command that supplies what is
    # missing. The missing-dist path is driven on a throwaway root so the
    # assertion holds whether or not this machine has built target/web.
    web_names = ("web cube", "web texture", "web skin", "web clip")
    web_lanes = [lane for lane in lanes() if lane.name in web_names]
    expect(
        [lane.name for lane in web_lanes] == list(web_names),
        f"the four browser lanes are registered: {[lane.name for lane in web_lanes]}",
    )
    expect(
        all(lane.needs == ("web-dist", "shirabe") for lane in web_lanes),
        "and each names the web dist and shirabe as its prerequisites",
    )
    # The texture lane has to carry the centre expectation itself: without it
    # the lane only proves "something bright", which a fallback white quad
    # clears as well as the purple texture (the mut seat's survivor E on the
    # pixel side). The value is the reading the reference browser run took;
    # dropping the flag from the lane reds this selftest.
    texture_command = next(lane.command for lane in web_lanes if lane.name == "web texture")
    expect(
        "--expect-centre" in texture_command
        and texture_command[texture_command.index("--expect-centre") + 1] == "128,32,127",
        f"the web texture lane pins the purple centre: {texture_command}",
    )
    with tempfile.TemporaryDirectory(prefix="verify-selftest-") as scratch:
        bare = Path(scratch)
        web_lane = Lane("web fixture", [sys.executable, "tools/web_probe.py"], needs=("web-dist",))
        reason = skip_reason(web_lane, bare)
        expect(
            reason is not None and WEB_DIST in reason and TAIRITSU_BUILD in reason,
            f"a missing dist skips with the command that builds it: {reason}",
        )
        listed = list_lines([web_lane], lambda lane: skip_reason(lane, bare))
        expect(
            listed == [f"web fixture  SKIPPED: {reason}"],
            f"and --list renders that skip as a SKIPPED line: {listed}",
        )
        # A built dist satisfies the prerequisite: the skip goes away.
        (bare / WEB_DIST).mkdir(parents=True)
        (bare / WEB_DIST / "index.html").write_text("<!doctype html>", encoding="utf-8")
        expect(web_dist_reason(bare) is None, "a built dist satisfies the web-dist prerequisite")
        # The other precondition: no shirabe on PATH names how to install it.
        saved_path = os.environ.get("PATH")
        os.environ["PATH"] = ""
        try:
            missing = shirabe_reason(ROOT)
        finally:
            if saved_path is None:
                os.environ.pop("PATH", None)
            else:
                os.environ["PATH"] = saved_path
        expect(
            missing is not None and "shirabe" in missing and "install" in missing,
            f"no shirabe on PATH skips naming how to install it: {missing}",
        )
    try:
        Lane("bad needs", ["true"], needs=("no-such-prereq",))
        refused = False
    except ValueError:
        refused = True
    expect(refused, "a lane naming an unknown prerequisite is refused")
    dist_there = (ROOT / WEB_DIST / "index.html").is_file()
    for lane in web_lanes:
        reason = skip_reason(lane)
        if not dist_there:
            expect(
                reason is not None and TAIRITSU_BUILD in reason,
                f"`{lane.name}` skips naming the dist build command while the dist is missing: {reason}",
            )
        elif shutil.which("shirabe") is None:
            expect(
                reason is not None and "shirabe" in reason,
                f"`{lane.name}` skips naming shirabe while it is not on PATH: {reason}",
            )
            # The positive branch is otherwise reachable only on a machine
            # where the dist is built AND shirabe is installed: a checker that
            # always answered "missing" stayed green here (the adversarial
            # seat measured it). A one-line shim named shirabe puts the branch
            # under test on any checkout.
            shim_dir = Path(tempfile.mkdtemp(prefix="verify-shim-"))
            shim = shim_dir / "shirabe"
            shim.write_text("#!/bin/sh\nexit 0\n")
            shim.chmod(0o755)
            try:
                environment = dict(os.environ)
                environment["PATH"] = f"{shim_dir}{os.pathsep}{environment.get('PATH', '')}"
                with mock.patch.dict(os.environ, environment):
                    expect(
                        shirabe_reason(ROOT) is None,
                        "shirabe on the PATH satisfies the prerequisite",
                    )
            finally:
                shutil.rmtree(shim_dir, ignore_errors=True)
        else:
            expect(reason is None, f"`{lane.name}` runs once the dist and shirabe are there")
    expect(
        'f"verify: {passed} passed, {len(failed)} failed, {len(skipped)} skipped "' in production,
        "the summary counts what passed, what failed and what was skipped",
    )

    # Every cargo-lane argument that looks like a repo path carries the tree:
    # the leak detector needs the tree's path in argv, and a lane that goes back
    # to relative paths would be invisible to it (measured: four lanes' leaks
    # unreadable). This is the pin; deleting it survives everything else.
    for lane in lanes():
        # Only the lanes that invoke the binary *directly through cargo* — the
        # python wrappers (still, cas, reload, …) resolve their scene to an
        # absolute path before the binary is started, so their own argv may be
        # relative without hiding a leak.
        if lane.command[0] != "cargo":
            continue
        for part in lane.command:
            if part.startswith(("scenes/", "target/")):
                raise AssertionError(
                    f"lane `{lane.name}` passes the relative path `{part}`: "
                    "the leak detector needs absolute paths in argv"
                )

    # The bash lanes join quoted paths into one shell string, and the pin runs
    # the **real** builders with a spaced root — the previous version quoted its
    # own sample and stayed green when one quote was deleted from the lane.
    #
    # The signature of a missing quote is not "a long token": bash splits
    # `…/dev with spaces/scenes/x.toml` into `…/dev`, `with`, `spaces/scenes/…`,
    # so the tell is a token that **equals a bare piece of the root** — the
    # prefix before the first space. Every quoted path must also survive whole.
    spaced_root = Path(str(ROOT) + " with spaces")
    prefix = str(ROOT)          # what an unquoted split leaves behind as a token
    for maker, label in ((pack_commands, "pack"), (chest_commands, "chest importer")):
        built = maker(spaced_root)
        chest_built = built
        # The commands must actually **carry** the root they were handed: a
        # builder that silently used the global would produce spaceless paths,
        # and both rules below would pass on them (measured by a delta review:
        # `chest_commands` with `root = ROOT` at the top stayed green). The
        # counts are exact per lane — `pack` has five tree-naming commands and
        # one pure-relative `still.py` call, `chest importer` four and two.
        expected_carrying = {"pack": 5, "chest importer": 4}[label]
        carrying = sum(1 for command in built if str(spaced_root) in command)
        if carrying != expected_carrying:
            raise AssertionError(
                f"`{label}`: {carrying} of {len(built)} commands carry the root they were "
                f"built for, expected {expected_carrying} — the builder is ignoring its "
                "argument, or a command lost its path"
            )
        # Roles, not only counts: every tree-carrying pack command must agree
        # on one target directory — the one the lane's own relative `still.py`
        # call reads (`target/pack/scene.toml`) — and the identity check must be
        # present by name. Two delta-review holes lived here: repointing every
        # tree command at `target/other` kept the count (and silently broke the
        # lane's own contract), and replacing the `cmp` with an echo that
        # mentions a root path kept it too.
        if label == "pack":
            # `--out` is a directory for `pack` and a file for `render`; the
            # agreement the lane needs is on the pack *directory*.
            def pack_dir(command: str) -> str | None:
                parts = shlex.split(command)
                if "--out" not in parts:
                    return None
                out = Path(parts[parts.index("--out") + 1])
                return str(out.parent if out.suffix else out)

            outs = {pack_dir(command) for command in built}
            outs.discard(None)
            # The directory is pinned to the one the lane's own relative
            # `still.py` call reads — an earlier version only required
            # agreement, and repointing every tree command at `target/other`
            # stayed green while silently breaking that contract.
            expect(
                outs == {str(spaced_root / "target/pack")},
                f"`{label}`: the pack directory is not the lane's contract: {outs}",
            )
            expect(
                any("still.py target/pack/scene.toml" in command for command in built),
                "`pack`: the still contract (`target/pack/scene.toml`) has no matching --out",
            )
            expect(
                any(command.startswith("cmp ") for command in built),
                "`pack`: the identity check (`cmp`) is gone",
            )
        for command in built:
            tokens = shlex.split(command)
            expect(
                prefix not in tokens,
                f"`{label}`: an unquoted path left the bare root `{prefix}` as a token: "
                f"{command[:120]}",
            )
            # And no token may be a *fragment* of a path. A split happens at
            # every space, so the pieces are an absolute prefix (caught above
            # when the space is in the root) and remainders — `spaces/scenes/
            # x.toml`, `y/scenes/s.toml`, or just `b.toml` when the space sits
            # inside the file name. A remainder has no `/` at the front and is
            # not one of the two kinds of relative path these lanes legitimately
            # carry: the tools they call, and the outputs under `target/`.
            for token in tokens:
                if Path(token).is_absolute() or token.startswith(("-", "tools/", "target/")):
                    continue
                if "/" in token or token.endswith((".toml", ".png", ".glb", ".json", ".wav")):
                    raise AssertionError(
                        f"`{label}`: `{token}` is a fragment of a path, not a path "
                        f"the lane means: {command[:140]}"
                    )

    # The fragment rule has teeth **independent of the bare-root rule**: a
    # clean root with a space in the middle of a path leaves no bare root at
    # all, and only the fragment rule can see it. Both directions, on a
    # synthetic command, so the rule cannot rot into decoration.
    def fragment_of(command: str) -> list[str]:
        found = []
        for token in shlex.split(command):
            if Path(token).is_absolute() or token.startswith(("-", "tools/", "target/")):
                continue
            if "/" in token or token.endswith((".toml", ".png", ".glb", ".json", ".wav")):
                found.append(token)
        return found

    clean = str(ROOT)
    expect(
        fragment_of(f"cargo run -- pack {clean}/scenes/a b.toml") == ["b.toml"],
        "the fragment rule sees a mid-path split with no bare root in sight",
    )
    expect(
        fragment_of(f"cargo run -- pack {shlex.quote(f'{clean}/scenes/a b.toml')}") == [],
        "and a quoted path leaves no fragment",
    )

    # A tree whose own path has a space: `ps` splits the binary field in the
    # middle, and the sensor must reassemble it rather than read a prefix. The
    # fixture row is built the way `ps` would render it.
    with tempfile.TemporaryDirectory(prefix="verify-selftest-spaced-") as scratch:
        # The tree sits under a parent that itself contains `/midori` — this
        # repository's own canonical `_worktree/midori/<slug>` layout. The
        # previous sensor searched for the LAST `/midori` in the row, which on
        # this shape lands in the *arguments* (the scene path contains it too),
        # rebuilt garbage fields, and stayed silent on a real leak — measured by
        # a delta review with a real leaked process under exactly this layout.
        spaced = str(Path(scratch) / "midori" / "tree two")
        Path(spaced).mkdir(parents=True)
        (Path(spaced) / "target" / "debug").mkdir(parents=True)
        marker = f"{spaced}/target"
        support.marker = marker
        support._root = Path(spaced)
        try:
            # `ps` renders the row with the binary field split at the space, and
            # that is exactly what `line.split(None, 3)` produces.
            row = f"  200  1310 {marker}/debug/midori run {spaced}/scenes/x.toml --watch"
            split_row = "  200  1310 " + " ".join(row.split()[2:])
            # And a shell that merely *mentions* our paths: its binary field is
            # `bash`, and the reassembly must refuse a candidate that does not
            # extend that field.
            mention = (
                f"  201  1310 bash -c '{marker}/debug/midori run {spaced}/scenes/x.toml --watch'"
            )
            _, seen = leftovers_from(
                "  PID  PPID COMMAND\n" + split_row + "\n" + mention, set()
            )
            expect(
                any(entry.startswith("200 ") for entry in seen),
                f"a leaked binary under a spaced tree is still ours: {seen}",
            )
            expect(
                not any(entry.startswith("201 ") for entry in seen),
                f"a shell that mentions our paths is a mention, not a leak: {seen}",
            )
        finally:
            support.marker = None
            support._root = None

    # row is then in the PARENT PATH, not the binary's name, and a first-hit
    # anchor rebuilt the bare prefix, failed the mention gate, and dropped a
    # real leak. The anchor is decided by the gate, not by first-hit.
    with tempfile.TemporaryDirectory(prefix="verify-selftest-midorispaced-") as scratch:
        spaced = str(Path(scratch) / "midori dev")
        Path(spaced).mkdir(parents=True)
        (Path(spaced) / "target" / "debug").mkdir(parents=True)
        marker = f"{spaced}/target"
        support.marker = marker
        support._root = Path(spaced)
        try:
            row = f"  210  1310 {marker}/debug/midori run {spaced}/scenes/x.toml --watch"
            split_row = "  210  1310 " + " ".join(row.split()[2:])
            _, seen = leftovers_from(
                "  PID  PPID COMMAND\n" + split_row + "\n" + split_row, set()
            )
            expect(
                any(entry.startswith("210 ") for entry in seen),
                f"a leaked binary under a `midori <x>` checkout is still ours: {seen}",
            )
        finally:
            support.marker = None
            support._root = None

    # Roles for the chest lane: its absolute consumers (validate / render) must
    # read from the tree's own target directory — the relative writers are
    # cwd-anchored, so a consumer pointing elsewhere would silently read a
    # different tree's board. (Measured by a delta review: repointing them at
    # `target/other` left the whole selftest green.)
    tree_target = str(ROOT / "target")
    consumers = [
        command for command in chest_commands(ROOT)
        if " validate " in f" {command} " or " render " in f" {command} "
    ]
    expect(
        len(consumers) == 2
        and all(f"{tree_target}{os.sep}board" in command for command in consumers),
        f"chest importer: the validate/render consumers must read {tree_target}/board…",
    )

    # The leftovers predicates: ours, not ours, and the wrapper that mentions us.
    root = str(ROOT)
    expect(
        ours(f"{target_dir()}/debug/midori", f"run {root}/scenes/x.toml --watch"),
        "our binary, running, our tree",
    )
    expect(
        ours(f"{target_dir()}/debug/midori", f"run {root}/scenes/x.toml --serve-mcp"),
        "the serving mode is ours too",
    )
    expect(
        not ours("/tmp/review-elsewhere/debug/midori", "run /tmp/review-elsewhere/scenes/x.toml --watch"),
        "another build of this project is not ours",
    )
    expect(
        not ours("bash", f"-c 'echo midori run {root}/…'"),
        "a shell that mentions the binary is not the binary",
    )
    # The compute probe has no subcommand: its first word is a flag, and a
    # probe hung on a readback is a survivor the sensor must still see.
    expect(
        ours(f"{target_dir()}/debug/midori-compute", f"--elements 100000 --out {root}/x.json"),
        "a hung compute probe is ours",
    )
    expect(
        not ours(f"{target_dir()}/debug/midori-compute", f"--elements 100000 --out /tmp/elsewhere.json"),
        "a probe referencing another tree is not ours",
    )

    # A display whose auth directory is gone has lost its wrapper.

    with tempfile.TemporaryDirectory(prefix="verify-selftest-") as scratch:
        auth = Path(scratch) / "xvfb-run.A" / "Xauthority"
        auth.parent.mkdir()
        auth.write_text("")
        line = f"Xvfb :100 -screen 0 800x560x24 -nolisten tcp -auth {auth}"
        expect(not orphan_display("Xvfb", line[len("Xvfb "):]), "an auth directory still there: not an orphan")
        shutil.rmtree(auth.parent)
        expect(orphan_display("Xvfb", line[len("Xvfb "):]), "an auth directory gone: an orphan")
        expect(
            not orphan_display("Xvfb", ":99 -screen 0 1600x1000x24 -nolisten tcp"),
            "a display with no -auth at all is not judged by this rule",
        )

    # The wiring, fed rows shaped exactly as `ps` prints them — pid, ppid,
    # binary, argv[1:]. The last review's S0 lived here: the orphan sensor was
    # fed argv[1:] alone, which never starts with `Xvfb`, so it never fired in
    # production while a selftest fed it whole command lines and called it
    # covered. A row that walks the same split the real code walks is what keeps
    # that hole closed.
    with tempfile.TemporaryDirectory(prefix="verify-selftest-ps-") as scratch:
        # Three displays, each with its own auth directory: one whose wrapper is
        # still there, one whose wrapper has cleaned up and gone, and — for the
        # sensor's exactness — a *different program* named like a display, and
        # one whose auth path contains a space (a `ps` row then shows the path
        # as several tokens, and the real directory is the last token's parent).
        def auth_dir(tag: str) -> Path:
            auth = Path(scratch) / f"xvfb-run.{tag}" / "Xauthority"
            auth.parent.mkdir()
            auth.write_text("")
            return auth

        living_auth, orphan_auth_path = auth_dir("living"), auth_dir("orphan")
        spaced_auth_dir = auth_dir("spaced").parent / "my dir"
        spaced_auth_dir.mkdir()
        spaced_auth = spaced_auth_dir / "Xauthority"
        # A second, *live* spaced display: the false positive the `any` form of
        # this rule produced — `/tmp/my` (the first token's parent) always
        # exists, but the real directory is the last token's parent, and a
        # wrapper alive is "every plausible location exists".
        spaced_live_auth_dir = auth_dir("spaced-live").parent / "my live dir"
        spaced_live_auth_dir.mkdir()
        spaced_live_auth = spaced_live_auth_dir / "Xauthority"
        live_auth = f"Xvfb :120 -screen 0 800x560x24 -nolisten tcp -auth {living_auth}"
        orphan_auth = f"Xvfb :121 -screen 0 800x560x24 -nolisten tcp -auth {orphan_auth_path}"
        spaced_auth_row = f"Xvfb :122 -screen 0 800x560x24 -nolisten tcp -auth {spaced_auth}"
        spaced_live_row = f"Xvfb :125 -screen 0 800x560x24 -nolisten tcp -auth {spaced_live_auth}"
        # The rows below that must NOT be flagged are load-bearing too: deleting
        # one is silent (nothing new enters `seen`), so the fixture itself is
        # pinned by pid.
        listing = "\n".join([
            "  PID  PPID COMMAND",
            f"  100  1310 bash -c 'echo midori run {scratch}/x.toml'",
            f"  101  1310 {target_dir()}/debug/midori run {ROOT}/scenes/x.toml --watch",
            # cargo's hash-named copy of the binary — the shape that leaked for
            # nine hours before anyone matched it.
            f"  106  1310 {target_dir()}/debug/build/midori-cli/9e97f0412ab6f161/out/midori_cli-9e97f0412ab6f161 run {ROOT}/scenes/x.toml --serve-mcp",
            # another subcommand that can outlive its caller — `render` was
            # invisible while only `run` was matched
            f"  107  1310 {target_dir()}/debug/midori render {ROOT}/scenes/x.toml --out /tmp/x.png",
            # a sibling worktree, in the shape production produces: the OTHER
            # tree's binary with the OTHER tree's scene (both gates must refuse it)
            f"  108  1310 /tmp/review-elsewhere/debug/midori run {ROOT}2/scenes/x.toml --watch",
            # a binary named to look like ours, anywhere else on the host
            f"  109  1310 /tmp/midori_evil run {ROOT}/scenes/x.toml --watch",

            # a different program under OUR target dir: the family gate's job —
            # deleting that gate leaves this row green
            f"  110  1310 {target_dir()}/debug/other-tool run {ROOT}/scenes/x.toml --watch",
            f"  102  1310 /tmp/review-elsewhere/debug/midori run /tmp/review-elsewhere/scenes/x.toml --watch",
            f"  103  1310 {live_auth}",
            f"  104  1310 {orphan_auth}",
            f"  111  1310 {spaced_auth_row}",
            f"  114  1310 {spaced_live_row}",
            # a sensor-exactness row: a *different program* named like a display,
            # with its auth directory deleted — the substring rule would flag it
            "  112  1310 Xvfb.debug :123 -auth /nonexistent/xvfb-run.GONE/Xauthority",
            # `-auth` with nothing after it: the sensor must refuse, not crash —
            # an earlier form of this extraction crashed the whole run here
            "  113  1310 Xvfb :124 -auth",
            "  105  1310 /usr/bin/Xvfb :99 -screen 0 1600x1000x24 -nolisten tcp",
        ])
        shutil.rmtree(orphan_auth_path.parent)
        shutil.rmtree(spaced_auth_dir)
        expect(
            "  110  1310" in listing and "  112  1310" in listing and "  114  1310" in listing,
            "the fixture still carries the family-gate, exactness and live-spaced rows",
        )
        first, seen = leftovers_from(listing, set())
        # First sample: nothing is reported yet — one sighting is not a leak.
        expect(first == set(), f"a single sample reports nothing: {first}")
        expect(
            # ours: our binary, the hash-named copy, the render leak; orphans:
            # the display whose wrapper cleaned up (104) and the spaced-path
            # display (111). The LIVE spaced display (114) must not be flagged.
            all(any(entry.startswith(f"{pid} ") for entry in seen) for pid in ("101", "104", "106", "107", "111"))
            and all(
                not any(entry.startswith(f"{pid} ") for entry in seen)
                for pid in ("100", "102", "108", "109", "110", "112", "113", "114", "103", "105")
            ),
            f"the sample saw exactly our four leaks and the two orphaned displays: {seen}",
        )
        second, _ = leftovers_from(listing, seen)
        expect(
            len(second) == 5
            and all(entry.startswith(("101 ", "104 ", "106 ", "107 ", "111 ")) for entry in second),
            f"two samples agree: our four leaks and the two orphaned displays: {second}",
        )
        # And a display that was only mid-teardown is not a leak: present in one
        # sample, gone from the next.
        _, seen = leftovers_from(listing, set())
        gone = listing.replace(orphan_auth, live_auth.replace(":120", ":121"))
        second, _ = leftovers_from(gone, seen)
        expect(
            not any(entry.startswith("104 ") for entry in second),
            "a display present in one sample and gone in the next is teardown, not a leak",
        )

    # The `plugins` lane judges the binary's own listing, and it must be able to
    # fail. (Its predecessor was a shell pipeline that could not: `grep -q` had
    # gone false on the count and drained the pipe the loop after it read.)
    good = "\n".join([PLUGIN_COUNT, *(f"{kind}{' ' * max(2, 17 - len(kind))}{PLUGIN_OF[kind]}  a summary" for kind in PLUGIN_KINDS)]) + "\n"
    expect(plugins_issue(good) is None, "the official listing passes")
    stale = good.replace(PLUGIN_COUNT, "7 plugin(s)")
    expect(plugins_issue(stale) == "the first line is `7 plugin(s)`, not `8 plugin(s)`", "a stale count is named")
    gone = good.replace("light.ambient", "light.dimmed")
    expect(
        plugins_issue(gone) == "the manifest no longer names light.ambient",
        "a kind that vanished is named — the light kinds included",
    )
    stranger = good + "light.candle      midori-light  a candle\n"
    expect(
        plugins_issue(stranger) == "kind(s) this list has not heard of: light.candle",
        "a kind this list has not heard of is named",
    )
    expect(plugins_issue("") == "said nothing", "silence is not a listing")
    expect(plugins_issue(PLUGIN_COUNT) == "the manifest no longer names anim.fsm", "a count with no kinds is named")
    doubled = good + good.splitlines()[1] + "\n"
    expect(plugins_issue(doubled) == f"{len(PLUGIN_KINDS) + 1} kind lines, not {len(PLUGIN_KINDS)} (a kind listed twice?)",
           "a kind listed twice is named")
    recounted = PLUGIN_COUNT + "\n" + good
    expect(plugins_issue(recounted) == "the count is printed again among the kinds", "a count printed twice is named")
    wrong_owner = "\n".join(
        line.replace("midori-light", "midori-model") if line.startswith("light.ambient") else line
        for line in good.splitlines()
    )
    expect(
        plugins_issue(wrong_owner) == "light.ambient is listed under midori-model, not midori-light",
        "a kind under another plugin's name is named",
    )
    # …and a lane that says so is a failed lane.
    ok, said = verdict(EXIT_FAILED, "plugins: the manifest no longer names light.ambient", "")
    expect(not ok and "no longer names" in said, f"a refused listing fails the lane: {said}")
    ok, said = verdict(0, "plugins: 8 plugin(s), 14 kinds, all listed", "")
    expect(ok, f"the official listing passes the lane: {said}")
    # The lane is in the list and runs the check rather than a shell pipeline.
    plugins_lanes = [lane for lane in lanes() if lane.name == "plugins"]
    expect(len(plugins_lanes) == 1 and "--plugins-lane" in plugins_lanes[0].command, "the plugins lane is the check")
    expect(
        not any("bash" in lane.command for lane in lanes() if lane.name == "plugins"),
        "no shell pipeline can hide a failed grep again",
    )

    print(f"verify selftest: {checks} assertions passed")
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
