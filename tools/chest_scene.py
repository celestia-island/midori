#!/usr/bin/env python3
"""chest_scene — turn a chest display board's model list into a midori scene.

M0's last line asks for the engine to be shown on a **real consumer**: chest's
device display board. That board's models are described by chest itself, in a
type it already uses for its holographic panel:

    interface SceneModel {
      id: string; name: string; glbUrl?: string; polemosNodeId?: string;
      position: {x, y, z}; rotation: {x, y, z}; scale: number;
      materialOverride: "auto" | "holographic" | "native";

      isBackground: boolean; autoCenter?: boolean;
    }

    Fields used for the 3D scene: id, glbUrl, position, rotation, scale,
    materialOverride, isBackground, autoCenter. Fields deliberately unused:
    - name_i18n: UI display metadata, not geometry — the scene's node id is
      the machine-readable name;
    - polemosNodeId: recorded as a comment on the node, for tracing back to
      chest's world graph.

(`packages/webui/src/composables/holographicBoard.ts` in shittim-chest.)

This tool turns a JSON array of those into a midori scene document, so running
the engine on the board is `midori render` on the file it writes. It is written
against that type as it is in the repository, and the field names are used
exactly: a payload that does not have them is refused rather than guessed at.

    python3 tools/chest_scene.py board.json --out scenes/chest/board.toml
    python3 tools/chest_scene.py --sample --out /tmp/board.json   # the shape, filled in

What it cannot do, and says so: chest's `glbUrl` is a URL served by chest, and a
midori scene names **files beside the scene**. So the tool writes the file's
basename into the scene and tells you which URLs have to be copied next to it —
fetching them is a separate step, because a scene document is not a downloader.

Materials. chest names a *role*, not a colour: `auto` means "decide by what the
asset is", and it resolves **after** load, from the model's `isBackground` — a
background model is the enclosure (`shell`), anything else is a device inside it
(`machine`). The importer used to flatten the two chest modes into two fixed
hexes (`#8fb6d9`, `#7fd4ff`) and draw the model in that colour, which threw away
exactly the distinction the panel makes. Each node now names its role
(`material = "native" | "machine" | "shell" | "holographic"`) and a managed role
additionally names its `accent`; the plugin decides how to draw it. A flat
`color` is no longer written for a managed role, and a native model writes
neither `accent` nor `color` — its file's own materials are the content.

Placement. chest places a board model in two steps. Phase 1 mounts a placeholder
with the wrapper **at the fixture**; Phase 2 replaces it with the real bytes,
keeping the wrapper at the fixture and moving the rig by `-fixture` — the file's
geometry is baked at world coordinates, so wrapper plus rig lands it back on the
fixture. The net transform of the picture is therefore *wrapper at the fixture,
rig at minus the fixture* (`updateModelGlb`'s `root.position.sub(placement)`),
not "wrapper at the fixture" alone, which is what this tool used to write: the
decoded board put every model twice its distance from the camera. The scene
therefore writes the fixture into `[nodes.transform]` — where the drawer stands
— and the negation into `config.offset`.

A model with no `glbUrl` is a placeholder in chest too, drawn as a box *on* the
fixture (`root.position.y += size / 2`) with no rig shift: it keeps the old
treatment and an `offset` of zero, which is omitted because zero is the default.

Real run-time state. The board's numbers as they were *loaded* are not the same
as its numbers as they were *stored*: chest frames the camera from the loaded
scene, tints by the resolved role and reads its colours from CSS. `--reference-
state` takes the JSON a headless browser measured off the live panel
(`{camera, theme, models:[{id, wrapper, rig, rotation, scale, materials}]}`) and
takes the camera, the per-model placement, the material roles and the two theme
colours from it instead of from the board export — so a corpus scene can be
regenerated from what actually ran. The board still supplies the asset names and
every model still has to appear by id in the measured state.

Exit codes: 0 written / 1 nothing to write / 2 the payload could not be used.
"""

from __future__ import annotations

import argparse
import json
import math
import re
import sys
from pathlib import Path
from urllib.parse import urlparse

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2

# What chest's `materialOverride` means for a scene, and what a measured
# material of chest's (three.js) engine is called there.
#
# `auto` is chest's "decide by the asset", and the decision is made after load
# from whether the model is the board's background: the enclosure is a `shell`,
# a device standing inside it is `machine`. `holographic` is a role of its own
# whichever layer it is on. `native` is not a role: the file's materials are.
AUTO_ROLES = (("shell", True), ("machine", False))
MATERIAL_OVERRIDES = ("auto", "holographic", "native")
# A measured material kind -> the role the scene names for it. chest's own
# `modelRole` is (`shell` | `machine`) for `auto`; these are the three.js
# material names it wears once resolved, plus `holo` for the holographic one.
MEASURED_KINDS = {
    "shell-dark": "shell",
    "machinery-dark": "machine",
    "clay-dark": "machine",
    "holo": "holographic",
}
# The roles whose look the scene decides (as opposed to the file's own).
MANAGED_ROLES = ("machine", "shell", "holographic")
DEFAULT_ACCENT = "#4091ff"
DEFAULT_HOLO_TIME_SCALE = 1.0
DEFAULT_BACKGROUND = "#0b1020"
WINDOW_WIDTH = 1280
WINDOW_HEIGHT = 720
# chest's own panel default, used when neither the measured state nor chest's
# `scene_configs` rows say otherwise.
DEFAULT_CAMERA = ((0.0, 2.4, 6.0), (0.0, 0.6, 0.0), 45.0)

NODE_ID = re.compile(r"^[a-z0-9][a-z0-9-]*$")
# A theme colour off CSS: three 0..255 integers in one string, `'64 145 255'`.
CSS_RGB = re.compile(r"^\s*(\d{1,3})\s+(\d{1,3})\s+(\d{1,3})\s*$")
# A measured colour as three.js writes it: the six hex digits of `getHexString`.
HEX6 = re.compile(r"^[0-9a-f]{6}$")
# three.js's tone-mapping names, as the scene spells them. Anything else is
# refused: a name the engine does not know is a look it will not reproduce, and
# guessing at one would hide that.
TONEMAPPINGS = {
    "ACESFilmicToneMapping": "aces",
    "NoToneMapping": "none",
}
# The light types this engine can draw. A type it cannot (Beam 0.20 has no
# hemisphere light) is either reported in the file or refused — never dropped.
LIGHT_TYPES = ("ambient", "directional", "hemisphere")


def node_id_of(model_id: str) -> str:
    """A chest model id as a midori node id.

    midori's node ids are lowercase letters, digits and hyphens, starting with a
    letter or digit — a chest id is any string (a UUID, a name with spaces, a
    capitalised name). The importer used the chest id verbatim, which produced
    scenes the engine **refused**: `id = "a b"` fails validate with "node id
    `a b` is not lowercase letters, digits and hyphens". Slugifying is the
    difference between a scene that is generated and a scene that can run.
    """
    slug = re.sub(r"[^a-z0-9]+", "-", model_id.lower()).strip("-")
    return slug or "model"


def refuse(message: str) -> int:
    print(f"chest-scene: {message}", file=sys.stderr)
    return EXIT_UNUSABLE


def role_of(entry: dict, index: int) -> str:
    """The material role chest's own numbers resolve to, for one model.

    `auto` is resolved here the way chest resolves it after load: the board's
    own background-drawing rule, `modelRole` in `holographicBoard.ts`. A model
    with no `isBackground` at all cannot be resolved, so it is refused — the
    guess "not background" is what the panel makes for a *stored* row
    (`m.is_background ?? false`), not for a payload this tool did not see made.
    """
    override = entry.get("materialOverride")
    if override == "native":
        return "native"
    if override == "holographic":
        return "holographic"
    if override == "auto":
        if "isBackground" not in entry:
            raise ValueError(
                f"model {index} says materialOverride 'auto' but no `isBackground`, "
                "so the role chest would resolve cannot be known"
            )
        background = entry["isBackground"]
        for role, wants_background in AUTO_ROLES:
            if background is wants_background:
                return role
        raise AssertionError("an isBackground that is a bool matched no auto role")
    raise ValueError(
        f"model {index} has materialOverride {override!r}, which is not "
        f"one of {list(MATERIAL_OVERRIDES)}"
    )


def model_of(entry: dict, index: int) -> dict:
    """One scene model, with every field chest declares checked."""
    if not isinstance(entry, dict):
        raise ValueError(f"model {index} is not an object")
    for field in ("id", "position", "rotation", "scale", "materialOverride", "isBackground"):
        if field not in entry:
            raise ValueError(f"model {index} has no `{field}`")
    # The flag is read by the background-first ordering whatever the material
    # is, so it is a boolean for every model, not only for an `auto` one.
    if not isinstance(entry["isBackground"], bool):
        raise ValueError(
            f"model {index} has isBackground {entry['isBackground']!r}, which is not a boolean"
        )
    for field in ("position", "rotation"):
        if not isinstance(entry[field], dict):
            raise ValueError(f"model {index} has `{field}` {entry[field]!r}, which is not an object")
        for axis in "xyz":
            if axis not in entry[field]:
                raise ValueError(f"model {index} names no `{axis}` in {field}")
    if not isinstance(entry["scale"], (int, float)) or entry["scale"] <= 0:
        raise ValueError(f"model {index} has scale {entry['scale']!r}, which is not positive")
    role_of(entry, index)
    return entry


def _numbers(value: object, count: int, what: str) -> tuple[float, ...]:
    """`count` finite numbers, or a refusal that names what was wrong."""
    if not isinstance(value, (list, tuple)) or len(value) != count:
        raise ValueError(f"{what} is {value!r}, which is not {count} numbers")
    out = []
    for item in value:
        if isinstance(item, bool) or not isinstance(item, (int, float)):
            raise ValueError(f"{what} has {item!r}, which is not a number")
        if not math.isfinite(item):
            raise ValueError(f"{what} has {item!r}, which is not finite")
        out.append(float(item))
    return tuple(out)


def hex_of_rgb(css: object, what: str) -> str:
    """A CSS `'64 145 255'` as `'#4091ff'`.

    chest reads these strings straight off the document (`--color-primary`), so
    they are three integers in 0..255. Anything else — a hex string, a float
    triple, a channel above 255 — is refused here rather than written into a
    scene, where a wrong colour is silent.
    """
    if not isinstance(css, str):
        raise ValueError(f"{what} is {css!r}, which is not a CSS triple like '64 145 255'")
    match = CSS_RGB.match(css)
    if match is None:
        raise ValueError(f"{what} is {css!r}, which does not match three integers like '64 145 255'")
    channels = [int(group) for group in match.groups()]
    for channel in channels:
        if channel > 255:
            raise ValueError(f"{what} is {css!r}, whose channel {channel} is outside 0..255")
    return "#" + "".join(f"{channel:02x}" for channel in channels)


def _uniform_scale(value: object, index: int, node: str) -> float:
    """A measured scale, which must be the same number on all three axes."""
    x, y, z = _numbers(value, 3, f"measured model {index} (`{node}`) scale")
    if not (x == y == z):
        raise ValueError(
            f"measured model {index} (`{node}`) has scale [{x}, {y}, {z}], which is not uniform"
        )
    if x <= 0:
        raise ValueError(f"measured model {index} (`{node}`) has scale {x}, which is not positive")
    return x


def _measured_roles(entry: dict, index: int, node: str) -> str:
    """The role every material on one measured model agrees on."""
    materials = entry.get("materials")
    if not isinstance(materials, list) or not materials:
        raise ValueError(f"measured model {index} (`{node}`) has no materials")
    kinds = []
    for material in materials:
        if not isinstance(material, dict) or "kind" not in material:
            raise ValueError(f"measured model {index} (`{node}`) has a material without `kind`")
        kind = material["kind"]
        role = MEASURED_KINDS.get(kind) if isinstance(kind, str) else None
        if role is None:
            raise ValueError(
                f"measured model {index} (`{node}`) has material kind {kind!r}, which is not "
                f"one of {sorted(MEASURED_KINDS)}"
            )
        if role not in kinds:
            kinds.append(role)
    if len(kinds) > 1:
        raise ValueError(
            f"measured model {index} (`{node}`) wears materials of different kinds "
            f"({', '.join(kinds)}); a node has one role"
        )
    return kinds[0]


def _hex6(value: object, what: str) -> str:
    """A measured colour (`'d3ddf1'`) as the scene's `'#d3ddf1'`.

    three.js reports a light's colour without the hash, so that — and only
    that — is what is accepted. A `'#d3ddf1'`, a CSS triple or a named colour
    is refused: three spellings of one colour is two chances to be wrong.
    """
    if not isinstance(value, str) or HEX6.match(value) is None:
        raise ValueError(f"{what} is {value!r}, which is not six hexadecimal digits like 'd3ddf1'")
    return "#" + value


def _non_negative(value: object, what: str) -> float:
    """A finite number that is not below zero — a light's intensity, mostly."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ValueError(f"{what} is {value!r}, which is not a number")
    if not math.isfinite(value):
        raise ValueError(f"{what} is {value!r}, which is not finite")
    if value < 0:
        raise ValueError(f"{what} is {value!r}, which is negative")
    return float(value)


def _lights_of(state: dict) -> list[dict]:
    """The measured lights, checked, in the order the panel had them.

    Every light the panel drew is reported: an `ambient` and a `directional`
    become nodes, a `hemisphere` is kept here as a `not drawn` report because
    the engine has no such light, and anything else is refused. A state with no
    `lights` key at all is not an error — it is a panel that measured none, and
    the engine's own light stands. Anything *else* in the key — an object, a
    string, a single light — is refused rather than read as "no lights": that
    would be the silent drop this whole path exists to avoid.
    """
    if "lights" not in state:
        return []
    lights = state["lights"]
    if not isinstance(lights, list):
        raise ValueError(f"the reference `lights` is {lights!r}, which is not an array")
    out = []
    for index, light in enumerate(lights):
        if not isinstance(light, dict):
            raise ValueError(f"measured light {index} is not an object")
        kind = light.get("type")
        if not isinstance(kind, str) or kind not in LIGHT_TYPES:
            raise ValueError(
                f"measured light {index} has type {kind!r}, which is not one of {list(LIGHT_TYPES)}"
            )
        if "intensity" not in light:
            raise ValueError(f"measured light {index} (`{kind}`) has no `intensity`")
        intensity = _non_negative(light["intensity"], f"measured light {index} (`{kind}`) intensity")
        if kind == "hemisphere":
            # Not drawn, but not dropped either: a hemisphere light's missing
            # contribution is why the panel looks the way it does, so the scene
            # says so where the light stood.
            for field in ("sky", "ground"):
                if field not in light:
                    raise ValueError(f"measured light {index} (`hemisphere`) has no `{field}`")
            out.append({
                "type": "hemisphere",
                "sky": _hex6(light["sky"], f"measured light {index} (`hemisphere`) sky"),
                "ground": _hex6(light["ground"], f"measured light {index} (`hemisphere`) ground"),
                "intensity": intensity,
            })
            continue
        if "color" not in light:
            raise ValueError(f"measured light {index} (`{kind}`) has no `color`")
        entry = {"type": kind, "color": _hex6(light["color"], f"measured light {index} ({kind}) color"),
                 "intensity": intensity}
        if kind == "directional":
            for field in ("position", "target"):
                if field not in light:
                    raise ValueError(f"measured light {index} (`directional`) has no `{field}`")
            # three.js puts an unwritten target at the origin, so a state that
            # omits it is indistinguishable from one that aimed at zero — which
            # is exactly why it is refused rather than defaulted here.
            entry["position"] = _numbers(light["position"], 3,
                                         f"measured light {index} (`directional`) position")
            entry["target"] = _numbers(light["target"], 3,
                                       f"measured light {index} (`directional`) target")
            if "castShadow" not in light:
                raise ValueError(f"measured light {index} (`directional`) has no `castShadow`")
            if not isinstance(light["castShadow"], bool):
                raise ValueError(
                    f"measured light {index} (`directional`) has castShadow {light['castShadow']!r}, "
                    "which is not a boolean"
                )
            entry["cast_shadow"] = light["castShadow"]
        out.append(entry)
    return out


def _rendering_of(state: dict) -> dict:
    """The measured tone mapping and exposure, as the camera will be set."""
    rendering = state.get("rendering")
    if not isinstance(rendering, dict):
        raise ValueError("the reference state has no `rendering`")
    for field in ("toneMapping", "exposure"):
        if field not in rendering:
            raise ValueError(f"the reference state's rendering has no `{field}`")
    name = rendering["toneMapping"]
    if not isinstance(name, str) or name not in TONEMAPPINGS:
        raise ValueError(
            f"the reference rendering's toneMapping is {name!r}, which is not one of "
            f"{sorted(TONEMAPPINGS)}"
        )
    exposure = _non_negative(rendering["exposure"], "the reference rendering's exposure")
    if exposure == 0.0:
        raise ValueError("the reference rendering's exposure is 0, which blackens every frame")
    return {"tonemapping": TONEMAPPINGS[name], "exposure": exposure}


def _environment_of(state: dict) -> float | None:
    """The measured environment's intensity when it is present, else `None`."""
    environment = state.get("environment")
    if not isinstance(environment, dict):
        raise ValueError("the reference state has no `environment`")
    if "present" not in environment:
        raise ValueError("the reference state's environment has no `present`")
    if not isinstance(environment["present"], bool):
        raise ValueError(
            f"the reference environment's present is {environment['present']!r}, "
            "which is not a boolean"
        )
    if not environment["present"]:
        return None
    if "intensity" not in environment:
        raise ValueError("the reference environment has no `intensity`")
    return _non_negative(environment["intensity"], "the reference environment's intensity")


def reference_of(state: object) -> dict:
    """A measured run-time state, checked, as the few facts a scene needs.

    The shape is the one the three.js reference capture (`capture_reference.py`,
    run in the three.js working copy) writes off the live panel:
    `camera{position, target, fov}`, `theme{primary, background}` as CSS
    triples, `rendering{toneMapping, exposure}`,
    `environment{present, intensity}`, `lights`, `viewport`, and one entry per
    node with the wrapper's and the rig's positions, the wrapper's rotation and
    scale, and the material each mesh wears. Nothing that is read is defaulted:
    a state that does not say what it was drawing is refused, because a
    silently-filled camera — or a silently-skipped light — is a scene of
    something else. What the state carries beyond this list (`camera.near`,
    `far` and `aspect`, `theme.mode` and `surface`, a sun's shadow distances)
    is not read at all: those belong to the browser's renderer and have no
    counterpart in a scene document.

    The viewport is the one exception, and it is reported: a state that does not
    carry one leaves the window at this tool's default, and `viewport_note` says
    that out loud so the caller can print it.
    """
    if not isinstance(state, dict):
        raise ValueError("the reference state is not an object")
    camera = state.get("camera")
    if not isinstance(camera, dict):
        raise ValueError("the reference state has no `camera`")
    for field in ("position", "target", "fov"):
        if field not in camera:
            raise ValueError(f"the reference state's camera has no `{field}`")
    position = _numbers(camera["position"], 3, "the reference camera position")
    target = _numbers(camera["target"], 3, "the reference camera target")
    fov = camera["fov"]
    if isinstance(fov, bool) or not isinstance(fov, (int, float)) or not math.isfinite(fov) \
            or not 0 < fov < 180:
        raise ValueError(f"the reference camera fov is {fov!r}, which is not between 0 and 180")

    theme = state.get("theme")
    if not isinstance(theme, dict):
        raise ValueError("the reference state has no `theme`")
    for field in ("primary", "background"):
        if field not in theme:
            raise ValueError(f"the reference state's theme has no `{field}`")
    accent = hex_of_rgb(theme["primary"], "the reference theme's primary")
    background = hex_of_rgb(theme["background"], "the reference theme's background")

    # The window: a measured viewport sizes it, and anything else leaves the
    # tool's default — which the note below makes visible rather than silent.
    viewport = state.get("viewport")
    size = None
    viewport_note = (
        f"the reference state carries no viewport; the window stays "
        f"{WINDOW_WIDTH}x{WINDOW_HEIGHT}"
    )
    if viewport is not None:
        size = []
        for field in ("width", "height"):
            value = viewport.get(field) if isinstance(viewport, dict) else None
            if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
                viewport_note = (
                    f"the reference viewport's {field} is {value!r}, which is not a positive "
                    f"integer; the window stays {WINDOW_WIDTH}x{WINDOW_HEIGHT}"
                )
                size = None
                break
            size.append(value)
        if size is not None:
            viewport_note = None

    entries = state.get("models")
    if not isinstance(entries, list) or not entries:
        raise ValueError("the reference state has no models")
    models: dict[str, dict] = {}
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict) or not isinstance(entry.get("id"), str) or not entry["id"]:
            raise ValueError(f"measured model {index} has no `id`")
        model_id = entry["id"]
        node = node_id_of(model_id)
        if node in models:
            raise ValueError(f"the reference state has two models that become the node `{node}`")
        for field in ("wrapper", "rig", "rotation", "scale", "materials"):
            if field not in entry:
                raise ValueError(f"measured model {index} (`{node}`) has no `{field}`")
        models[node] = {
            "node": node,
            "wrapper": _numbers(entry["wrapper"], 3, f"measured model {index} (`{node}`) wrapper"),
            "rig": _numbers(entry["rig"], 3, f"measured model {index} (`{node}`) rig"),
            "rotation": _numbers(entry["rotation"], 3, f"measured model {index} (`{node}`) rotation"),
            "scale": _uniform_scale(entry["scale"], index, node),
            "role": _measured_roles(entry, index, node),
        }
    return {
        "position": position,
        "target": target,
        "fov": float(fov),
        "accent": accent,
        "background": background,
        "viewport": None if size is None else tuple(size),
        "viewport_note": viewport_note,
        "rendering": _rendering_of(state),
        "environment": _environment_of(state),
        "lights": _lights_of(state),
        "models": models,
    }


def _signed_zero(value: float) -> float:
    """`value`, with a zero's sign dropped.

    `-0.0` is the negation of `0.0`, and a fixture with a zero axis (or a
    measured rig with one) produces it. It is the same place, but it is not the
    same text: a scene that writes `offset = [1.5, 0.25, -0.0]` invites the
    reader to wonder what the sign means. Zero is zero.
    """
    return 0.0 if value == 0.0 else value


def _resolve(entry: dict, index: int, reference: dict | None,
             unmatched: set[str] | None = None) -> dict:
    """One model as the scene will place and draw it.

    Without a measured state the board export is the only word on placement:
    the wrapper stands at the model's position and the offset negates it, which
    is what chest's two-phase load adds up to. With one, its word wins, and the
    offset is the *measured* rig's shift — the number the running panel used,
    including the no-shift case of a placeholder.

    `unmatched`, when given, is the set of measured nodes still waiting for a
    board model; the one this call draws is removed from it, so a scene can
    refuse a state that measured something the board does not have.
    """
    unmatched = set() if unmatched is None else unmatched
    node = node_id_of(entry["id"])
    place = {
        "node": node,
        "rotation": [float(entry["rotation"][axis]) for axis in "xyz"],
        "scale": float(entry["scale"]),
        "role": role_of(entry, index),
    }
    if reference is None:
        fixture = [float(entry["position"][axis]) for axis in "xyz"]
        if not entry.get("glbUrl"):
            # A placeholder is never shifted in chest (`root.position.y += …`
            # and nothing else): the scene keeps its old treatment — the node
            # stands at the model's position and there is no rig — so this is
            # the one case where wrapper and offset do *not* cancel.
            place.update(wrapper=fixture, offset=[0.0, 0.0, 0.0])
            return place
        place.update(wrapper=fixture, offset=[_signed_zero(-value) for value in fixture])
        return place
    measured = reference["models"].get(node)
    if measured is None:
        raise ValueError(f"the board's model {index} (`{node}`) is not in the measured state")
    unmatched.discard(node)
    place.update(
        wrapper=list(measured["wrapper"]),
        offset=list(measured["rig"]),
        rotation=list(measured["rotation"]),
        scale=measured["scale"],
        role=measured["role"],
    )
    return place


def _lit(reference: dict) -> bool:
    """Whether the measured state has any light of its own to draw.

    A panel that measured no lights, and no environment either, is one the
    engine's default light is correct for: the scene then says nothing about
    lights at all, and the default keeps standing.
    """
    return bool(reference["lights"]) or reference["environment"] is not None


def _light_lines(reference: dict) -> list[str]:
    """The light nodes of a measured state, in the order the panel had them.

    Node ids count position in the *whole* `lights` array, so
    `light-directional-1` is the second light whatever kind the first was — a
    reader can join a node back to the measurement by its number. A hemisphere
    light gets a comment where it stood and no node: this engine has none, and a
    silently-missing light is a picture that looks subtly wrong with no way to
    find out why.
    """
    lines: list[str] = []
    for index, light in enumerate(reference["lights"]):
        kind = light["type"]
        name = f"light-{kind}-{index}"
        if kind == "hemisphere":
            lines.append(
                f"# not drawn: a hemisphere light (sky {light['sky']}, "
                f"ground {light['ground']}, intensity {light['intensity']!r}) — "
                "this engine has none; the environment's diffuse light stands in"
            )
            continue
        lines += [
            "[[nodes]]",
            f"id = {json.dumps(name)}",
            f"kind = {json.dumps('light.' + kind)}",
        ]
        if kind == "directional":
            # A directional light is aimed, so it has a place: the measured
            # position, with what it points at in its config.
            lines += [
                "[nodes.transform]",
                *[f"{axis} = {value!r}" for axis, value in zip("xyz", light["position"])],
            ]
        lines += [
            "[nodes.config]",
        ]
        if kind == "directional":
            lines.append("look_at = [" + ", ".join(repr(value) for value in light["target"]) + "]")
        lines += [
            f"color = {json.dumps(light['color'])}",
            f"intensity = {light['intensity']!r}",
        ]
        if kind == "directional":
            lines.append(f"shadows = {'true' if light['cast_shadow'] else 'false'}")
        lines.append("")
    if reference["environment"] is not None:
        lines += [
            "[[nodes]]",
            'id = "light-environment"',
            'kind = "light.environment"',
            "[nodes.config]",
            'preset = "studio"',
            f"intensity = {reference['environment']!r}",
            "",
        ]
    return lines


def scene_of(models: list[dict], title: str,
              sample_note: str | None = None,
              chest_scene: dict | None = None,
              reference_state: dict | None = None) -> tuple[str, list[str]]:
    """The scene document, and the URLs whose files must be copied beside it.

    `chest_scene` is the `attrs` of chest's `scene_configs` row; `reference_state`
    is the measured run-time state already checked by `reference_of`, and it
    wins over the row for every fact it carries (camera, material roles, the two
    theme colours, the viewport size).
    """
    accent = (reference_state or {}).get("accent", DEFAULT_ACCENT)
    # `holo_time_scale` is chest's own knob for the holographic beam; the scene
    # carries it through when the row has it, at chest's default otherwise.
    time_scale = DEFAULT_HOLO_TIME_SCALE
    if chest_scene and "holo_time_scale" in chest_scene:
        value = chest_scene["holo_time_scale"]
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
            raise ValueError(f"scene config's holo_time_scale is {value!r}, which is not a number")
        time_scale = float(value)

    if reference_state is not None:
        position = reference_state["position"]
        target = reference_state["target"]
        fov = reference_state["fov"]
    elif chest_scene:
        # A row is either read for its camera or not; half a camera is refused
        # by name rather than raised as a `KeyError` at the reader.
        for field in ("camera_position_x", "camera_position_y", "camera_position_z",
                      "camera_target_x", "camera_target_y", "camera_target_z", "camera_fov"):
            if field not in chest_scene:
                raise ValueError(f"scene config has no `{field}`, so it names no camera")
        position = tuple(float(chest_scene[f"camera_position_{axis}"]) for axis in "xyz")
        target = tuple(float(chest_scene[f"camera_target_{axis}"]) for axis in "xyz")
        fov = float(chest_scene["camera_fov"])
    else:
        position, target, fov = DEFAULT_CAMERA

    background = DEFAULT_BACKGROUND
    if reference_state is not None:
        background = reference_state["background"]
    elif chest_scene and chest_scene.get("background_color"):
        background = chest_scene["background_color"]
    if not isinstance(background, str):
        raise ValueError(f"the background is {background!r}, which is not a colour")

    width, height = WINDOW_WIDTH, WINDOW_HEIGHT
    if reference_state is not None and reference_state["viewport"] is not None:
        width, height = reference_state["viewport"]

    # The header says what this file's numbers are, and only that. Which it
    # is depends on how the tool was called — a sample, a board export, or a
    # board export placed by a measured state — and the file names the one
    # that produced it. (It used to carry the sample's paragraph
    # unconditionally, under a state-placed scene, contradicting itself.)
    lines = [
        "# A chest display board, as a midori scene.",
        "#",
        "# Written by `tools/chest_scene.py` from the model list chest's holographic",
        "# panel already uses (`SceneModel` in `holographicBoard.ts`). Every node below",
        "# is one of those models.",
        *(
            [
                "#",
                "# **This one is the shape, not chest's data**: `--sample` fills the",
                "# model list with plausible values so the pipeline can be exercised",
                "# before real data arrives.",
            ]
            if sample_note is not None
            else []
        ),
        *(
            [
                "#",
                "# The model list is chest's own export; the placement, the camera, the",
                "# material roles and the lights are **not** the board export's: they are",
                "# the run-time state a headless browser measured off the live panel",
                "# (`--reference-state`) — the wrapper where chest put each model, the",
                "# rig's own shift, the role each material resolved to, the lights and",
                "# the theme's colours. The model list supplies the asset names and the",
                "# names of the devices; the state supplies the rest.",
            ]
            if reference_state is not None
            else [
                "#",
                "# The model list is chest's own export and every number below is the",
                "# board's: a board exported from chest makes this a scene of real data.",
            ]
        ),
        *([] if sample_note is None else [f"#\n# {sample_note}"]),
        f"schema = 1",
        f'id = "chest-board"',
        "",
        "[window]",
        f"title = {json.dumps(title)}",
        f"width = {width}",
        f"height = {height}",
        f'background = "{background}"',
        "",
        "[camera]",
        'mode = "3d"',
        f"fov = {fov}",
        "position = [" + ", ".join(repr(value) for value in position) + "]",
        "look_at = [" + ", ".join(repr(value) for value in target) + "]",
        *([] if reference_state is None else [
            f"tonemapping = {json.dumps(reference_state['rendering']['tonemapping'])}",
            f"exposure = {reference_state['rendering']['exposure']!r}",
            # The panel's own lights are in this file (below); the engine's
            # default light would be a second, wrong sun over them.
            *(['lights = "scene"'] if _lit(reference_state) else []),
        ]),
        "",
    ]
    needed: list[str] = []
    # Lights come first: they are how everything else is seen, and the panel
    # had them before it had a device to light.
    if reference_state is not None:
        for line in _light_lines(reference_state):
            lines.append(line)
        lines.append("")
    # Background models first: they are the enclosure, and drawing the internals
    # over it is the board's own order.
    ordered = sorted(enumerate(models), key=lambda pair: (not pair[1]["isBackground"], pair[0]))
    # A measured state is joined to the board by id, both ways: every board
    # model needs its measured numbers, and a measured model the board does not
    # have is a state of something else — refused, not silently dropped.
    unmatched = set() if reference_state is None else set(reference_state["models"])
    for index, model in ordered:
        place = _resolve(model, index, reference_state, unmatched)
        name = place["node"]
        wrapper = place["wrapper"]
        lines += [
            "[[nodes]]",
            f"id = {json.dumps(name)}",
            'kind = "model.gltf"',
            "[nodes.transform]",
            *[f"{axis} = {value!r}" for axis, value in zip("xyz", wrapper)],
            "[nodes.config]",
        ]
        url = model.get("glbUrl")
        if url:
            base = Path(urlparse(url).path).name or "model.glb"
            lines.append(f"asset = {json.dumps(base)}")
            needed.append(url)
        else:
            # chest allows a model with no asset: its `polemosNodeId` is a node
            # in the world graph with nothing to draw. A scene cannot name a file
            # that is not there, so these are left out, with a comment saying
            # which — an omission that is visible rather than silent.
            lines.append('asset = "MISSING.glb"')
        lines.append(f"scale = {float(place['scale'])!r}")
        # The envelope places a node; it does not turn it. A model's own turn is
        # the model's, and chest's numbers are radians already.
        if any(place["rotation"]):
            lines.append("rotate = [" + ", ".join(repr(value) for value in place["rotation"]) + "]")
        role = place["role"]
        lines.append(f"material = {json.dumps(role)}")
        if role in MANAGED_ROLES:
            # A managed role is drawn by the plugin, from the role and this
            # accent — never from a flat colour the importer picked.
            lines.append(f"accent = {json.dumps(accent)}")
            if role == "holographic":
                lines.append(f"time_scale = {time_scale!r}")
        # The rig's shift: the wrapper stands at the fixture, the file's geometry
        # is baked at world coordinates, and the rig moves it back. A near-zero
        # shift is the placeholder's (chest never shifts one) and is left to the
        # default rather than written out as `-0.0`.
        offset = [_signed_zero(value) for value in place["offset"]]
        if any(value != 0.0 for value in offset):
            lines.append("offset = [" + ", ".join(repr(value) for value in offset) + "]")
        if not url:
            lines.append(
                f"# `{name}` has no glbUrl in the board; it is a node without a model"
            )
        lines.append("")
    if unmatched:
        raise ValueError(
            "the measured state has model(s) the board does not have: "
            + ", ".join(sorted(unmatched))
        )
    return "\n".join(lines), needed


def sample() -> list[dict]:
    """A payload in chest's shape, with the fields filled in.

    Deliberately not called "data": it is the *shape*, so the importer and the
    scene can be exercised before a real export is at hand. A real board comes
    out of chest with the same field names.
    """
    return [
        {
            "id": "enclosure",
            "name": "Tank",
            "glbUrl": "https://chest.example/models/tank.glb",
            "position": {"x": 0.0, "y": 0.0, "z": 0.0},
            "rotation": {"x": 0.0, "y": 0.0, "z": 0.0},
            "scale": 1.0,
            "materialOverride": "holographic",
            "isBackground": True,
        },
        {
            "id": "pump-a",
            "name": "Pump A",
            "glbUrl": "https://chest.example/models/pump.glb",
            "polemosNodeId": "n-1001",
            "position": {"x": -0.8, "y": 0.2, "z": 0.1},
            "rotation": {"x": 0.0, "y": 1.5707963, "z": 0.0},
            "scale": 0.5,
            "materialOverride": "native",
            "isBackground": False,
        },
        {
            "id": "pump-b",
            "name": "Pump B",
            "glbUrl": "https://chest.example/models/pump.glb",
            "polemosNodeId": "n-1002",
            "position": {"x": 0.8, "y": 0.2, "z": 0.1},
            "rotation": {"x": 0.0, "y": -1.5707963, "z": 0.0},
            "scale": 0.5,
            "materialOverride": "native",
            "isBackground": False,
        },
    ]


def sample_reference() -> dict:
    """A measured run-time state in the shape `capture_reference.py` writes.

    The fixture for everything that needs a *measured* state before a browser is
    at hand: it is the sample board as chest's own load would have left it —
    wrapper at the fixture, rig at minus the fixture, one resolved material per
    model, and chest's theme triples in the panel's own spelling. Deliberately
    not the sample board's own numbers, so a test can tell which input won: the
    camera stands elsewhere and the viewport is not the window default.

    The lights are a small panel's own: an ambient fill, a shadowed key light
    and a hemisphere light the engine has no counterpart for — the three cases
    the importer has to tell apart. Their numbers are deliberate ones (an
    intensity no default would be) so an assertion can name them exactly.
    """
    def placed(model: dict, role: str) -> dict:
        fixture = [float(model["position"][axis]) for axis in "xyz"]
        return {
            "id": model["id"],
            "wrapper": fixture,
            "rig": [-value for value in fixture],
            "rotation": [float(model["rotation"][axis]) for axis in "xyz"],
            "scale": [float(model["scale"])] * 3,
            "materials": [{"kind": MEASURED_OF_ROLE[role]}],
        }

    models = sample()
    return {
        "camera": {
            "position": [4.5, 6.0, -9.0],
            "target": [0.25, 0.5, 3.0],
            "fov": 38,
            "near": 0.1,
            "far": 512.0,
            "aspect": 2.2222222222222223,
        },
        "theme": {"mode": "dark", "background": "16 24 40", "primary": "64 145 255",
                  "surface": "24 34 56"},
        "viewport": {"width": 1600, "height": 720},
        "rendering": {"toneMapping": "ACESFilmicToneMapping", "exposure": 1.15,
                      "outputColorSpace": "srgb"},
        "environment": {"present": True, "intensity": 1},
        "lights": [
            {"type": "ambient", "color": "ffffff", "intensity": 0.4},
            {
                "type": "directional",
                "color": "d3ddf1",
                "intensity": 0.5,
                "position": [87.75526976624258, 53.40992351651496, -62.01929295158092],
                "target": [8.698803901672363, 0, 16.967491149902344],
                "castShadow": True,
                "shadow": {"near": 1, "far": 300, "bias": -0.0003},
            },
            {"type": "hemisphere", "color": "b0c4de", "intensity": 0.2,
             "sky": "b0c4de", "ground": "3a3a4a"},
        ],
        "models": [
            placed(models[0], "holographic"),
            # The native pumps are drawn with their own materials; a measured
            # material still has a kind, and these are dark ones the fixture
            # shares with a device.
            placed(models[1], "machine"),
            placed(models[2], "machine"),
        ],
    }


# The three.js material name chest's engine wears for a role it resolved —
# the inverse of `MEASURED_KINDS`, written once so the two cannot drift.
MEASURED_OF_ROLE = {role: kind for kind, role in MEASURED_KINDS.items()}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("board", type=Path, nargs="?", help="a JSON array of chest SceneModels")
    parser.add_argument("--out", type=Path, help="where the scene goes")
    parser.add_argument("--sample", action="store_true", help="write the shape, not a scene")
    parser.add_argument("--scene-config", type=Path, default=None,
                        help="chest's scene_configs row (camera/background): the panel's own framing")
    parser.add_argument("--reference-state", type=Path, default=None,
                        help="the run-time state a headless browser measured off the live panel")
    parser.add_argument("--title", default="chest board", help="the window's title")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic")
    args = parser.parse_args()

    if args.selftest:
        return selftest()

    if not args.selftest and args.out is None:
        return refuse("--out is required")
    if args.sample:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        # The file itself says it is the shape, not the board's data: a JSON
        # array has no header to carry that, so the first element carries a
        # field that says it. The importer reads `sample: true` as "this is the
        # fixture" and writes the same note into the scene's own header.
        payload = {"sample": True, "models": sample()}
        args.out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"chest-scene: the shape written to {args.out}", file=sys.stderr)
        return EXIT_OK
    if args.board is None:
        return refuse("a board JSON file is required (or --sample)")
    try:
        envelope = json.loads(args.board.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        return refuse(f"{args.board}: {error}")
    # `{"sample": true, "models": [...]}` is what `--sample` writes — the file
    # says it is the fixture. A bare array is a board exported from chest. Both
    # are accepted; the difference is recorded in the scene's header, so a
    # reader of the scene knows whether the numbers are real.
    sample_note = None
    if isinstance(envelope, dict) and envelope.get("sample") is True:
        payload = envelope.get("models", [])
        sample_note = "the fixture written by --sample; the numbers are plausible, not the board's"
    elif isinstance(envelope, list):
        payload = envelope
    else:
        return refuse(f"{args.board} is not an array of models")
    try:
        models = [model_of(entry, index) for index, entry in enumerate(payload)]
    except ValueError as error:
        return refuse(str(error))
    if not models:
        return refuse("the board has no models")

    chest_scene_attrs = None
    if args.scene_config:
        try:
            rows = json.loads(args.scene_config.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            return refuse(f"{args.scene_config}: {error}")
        if not isinstance(rows, list) or not rows:
            return refuse(f"{args.scene_config} is not a non-empty array of scene-config rows")
        if not isinstance(rows[0], dict):
            return refuse(f"{args.scene_config}: the first row is not an object")
        chest_scene_attrs = rows[0].get("attrs")
        if not isinstance(chest_scene_attrs, dict):
            return refuse(f"{args.scene_config}: the first row carries no attrs")

    reference = None
    if args.reference_state:
        try:
            measured = json.loads(args.reference_state.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            return refuse(f"{args.reference_state}: {error}")
        try:
            reference = reference_of(measured)
        except ValueError as error:
            return refuse(f"{args.reference_state}: {error}")
        if reference["viewport_note"]:
            print(f"chest-scene: {reference['viewport_note']}", file=sys.stderr)
    try:
        text, needed = scene_of(models, args.title, sample_note=sample_note,
                                chest_scene=chest_scene_attrs, reference_state=reference)
    except ValueError as error:
        return refuse(str(error))
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(text + "\n", encoding="utf-8")
    print(
        f"chest-scene: {len(models)} model(s) written to {args.out}",
        file=sys.stderr,
    )
    if needed:
        print(
            f"chest-scene: {len(needed)} file(s) have to be copied beside the scene, "
            "by their basenames:",
            file=sys.stderr,
        )
        for url in needed:
            print(f"  {url} -> {Path(urlparse(url).path).name}", file=sys.stderr)
    return EXIT_OK


def _refuses(call, what: str) -> str:
    """The message of a refusal, or an assertion failure naming what was let through."""
    try:
        call()
    except ValueError as error:
        return str(error)
    raise AssertionError(f"{what} must be refused")


def _config_keys(text: str, node: str) -> set[str]:
    """The keys of one node's `[nodes.config]` table, as written."""
    section = text.split(f'id = "{node}"\n', 1)[1]
    config = section.split("[nodes.config]\n", 1)[1]
    for marker in ("[[nodes]]", ):
        config = config.split(marker, 1)[0]
    keys = set()
    for line in config.splitlines():
        if line and not line.startswith("#") and " = " in line:
            keys.add(line.split(" = ", 1)[0])
    return keys


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    # Every field chest declares is required, and refused by name when missing.
    good = sample()[1]
    expect(model_of(good, 0) is good, "a complete model is accepted")
    for missing in ("id", "position", "rotation", "scale", "materialOverride", "isBackground"):
        broken = {key: value for key, value in good.items() if key != missing}
        expect(missing in _refuses(lambda: model_of(broken, 3), f"a model without `{missing}`"),
               f"the refusal names `{missing}`")
    # A material mode chest does not declare is refused rather than mapped to
    # something that looks plausible.
    for mode in ("shiny", "", None, "shell", "machine"):
        expect("materialOverride" in _refuses(
            lambda: model_of({**good, "materialOverride": mode}, 0),
            f"materialOverride {mode!r}"), f"materialOverride {mode!r} is named in the refusal")
    # `auto` without the flag it is resolved from cannot be resolved.
    without_flag = {key: value for key, value in good.items() if key != "isBackground"}
    without_flag["materialOverride"] = "auto"
    expect("isBackground" in _refuses(lambda: model_of(without_flag, 0), "auto with no isBackground"),
           "auto without isBackground is refused by name")
    expect("boolean" in _refuses(lambda: model_of({**good, "isBackground": "yes"}, 0),
                                 "a non-boolean isBackground"), "a non-boolean isBackground is refused")
    # A scale of zero or less is not a model.
    for scale in (0, -1):
        expect("scale" in _refuses(lambda: model_of({**good, "scale": scale}, 0), f"scale {scale}"),
               f"scale {scale} is refused")

    # --- The material contract -------------------------------------------
    # The two flat colours the importer used to invent are gone from the scene
    # entirely: a managed role is drawn by the plugin, from the role + accent.
    text, _ = scene_of(sample(), "a board")
    expect("color = " not in text, "no node carries a flat `color` any more")
    expect("native = true" not in text, "no node carries the old `native = true` flag")
    expect("#8fb6d9" not in text and "#7fd4ff" not in text,
           "the invented flat colours #8fb6d9 / #7fd4ff are gone")
    # auto resolves by the flag chest resolves it by, not by a colour.
    for background, role in ((False, "machine"), (True, "shell")):
        entry = {**good, "materialOverride": "auto", "isBackground": background}
        expect(role_of(entry, 0) == role, f"auto + isBackground={background} is {role}")
    for override, role in (("native", "native"), ("holographic", "holographic")):
        for background in (False, True):
            entry = {**good, "materialOverride": override, "isBackground": background}
            expect(role_of(entry, 0) == role, f"{override} + isBackground={background} is {role}")
    # Three roles through the document, each written as it must be.
    # `good` is `pump-a`, which is turned; these four are not, so the key sets
    # below are about the material contract and nothing else.
    unturned = {**good, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0}}
    mixed = [
        {**unturned, "id": "machine", "materialOverride": "auto", "isBackground": False},
        {**unturned, "id": "shell", "materialOverride": "auto", "isBackground": True},
        {**unturned, "id": "holo", "materialOverride": "holographic", "isBackground": False},
        {**unturned, "id": "kept", "materialOverride": "native", "isBackground": False},
    ]
    text, _ = scene_of(mixed, "a board")
    for node, role in (("machine", "machine"), ("shell", "shell"), ("holo", "holographic"),
                       ("kept", "native")):
        expect(f'material = "{role}"' in text, f"`{node}` declares material = {role!r}")
    expect(_config_keys(text, "machine") == {"asset", "scale", "material", "accent", "offset"},
           f"a machine node: {_config_keys(text, 'machine')}")
    expect(_config_keys(text, "shell") == {"asset", "scale", "material", "accent", "offset"},
           f"a shell node: {_config_keys(text, 'shell')}")
    expect(_config_keys(text, "holo") ==
           {"asset", "scale", "material", "accent", "time_scale", "offset"},
           f"a holographic node: {_config_keys(text, 'holo')}")
    expect(_config_keys(text, "kept") == {"asset", "scale", "material", "offset"},
           f"a native node writes no accent: {_config_keys(text, 'kept')}")
    expect(text.count(f'accent = "{DEFAULT_ACCENT}"') == 3, "every managed role carries the accent")
    expect(text.count("accent = ") == 3, "and native does not")
    expect(text.count("time_scale = 1.0") == 1, "only the holographic role carries time_scale")
    # chest's own knob for the beam wins over the default when the row has it.
    knobs = {"camera_fov": 42.0, "camera_position_x": 9.0, "camera_position_y": 12.0,
             "camera_position_z": -20.0, "camera_target_x": 14.0, "camera_target_y": 1.5,
             "camera_target_z": 20.0, "holo_time_scale": 0.25}
    text, _ = scene_of(mixed, "a board", chest_scene=knobs)
    expect("time_scale = 0.25" in text, "chest's holo_time_scale is carried through")
    # A row without a camera is refused by name, not indexed into.
    expect("camera_position_x" in _refuses(
        lambda: scene_of(mixed, "a board", chest_scene={"holo_time_scale": 0.25}),
        "a row with no camera"), "a row with only the knob is refused by the field it lacks")

    # --- The placement contract ------------------------------------------
    # chest's Phase1 placeholder -> Phase2 bytes adds up to the wrapper at the
    # fixture and the rig at minus the fixture. The scene says both, and the old
    # export said only the first: every model stood twice its distance away.
    placed = [{"id": axis, **{key: value for key, value in good.items() if key != "id"},
               "position": {"x": 27.11, "y": 1.76, "z": 24.86}} for axis in ("a",)]
    text, _ = scene_of(placed, "a board")
    expect("x = 27.11\n" in text and "y = 1.76\n" in text,
           "the wrapper stands at the fixture")
    expect("offset = [-27.11, -1.76, -24.86]" in text,
           f"the rig negates the fixture: {text.split('[nodes.config]')[0]}")
    # A negative coordinate on every axis: the negation is of the number, not
    # of its sign.
    negative = [{**good, "position": {"x": -1.5, "y": -0.25, "z": 0.0}}]
    text, _ = scene_of(negative, "a board")
    expect("x = -1.5\n" in text and "-x = " not in text, "a negative fixture is written signed")
    expect("offset = [1.5, 0.25]" not in text and "offset = [1.5, 0.25, 0.0]" in text,
           "the offset is the exact negation, zeros included")
    # Zero is the default, so it is not written — and `-0.0` never is.
    origin = [{**good, "position": {"x": 0.0, "y": 0.0, "z": 0.0}}]
    text, _ = scene_of(origin, "a board")
    expect("offset" not in text, "a model at the origin writes no offset")
    expect("-0.0" not in text, "and certainly not a negative zero")
    # The two halves cancel: the wrapper sits at the fixture, the rig shift is
    # its negation, so the file's world-baked geometry lands back on the fixture
    # (wrapper + offset == 0, and the fixture is where the drawer stands).
    for fixture in ({"x": 27.11, "y": 1.76, "z": 24.86},
                    {"x": -0.8, "y": 0.2, "z": 0.1},
                    {"x": -1.5, "y": -33.25, "z": 7.0}):
        text, _ = scene_of([{**good, "position": fixture}], "a board")
        transform = re.search(r"\[nodes\.transform\]\n(.*?)\n\[nodes\.config\]", text, re.S).group(1)
        written = re.findall(r"^([xyz]) = (\S+)$", transform, re.M)
        wrapper = [float(dict(written)[axis]) for axis in "xyz"]
        offset = [float(value) for value in
                  re.search(r"offset = \[(.*?)\]", text).group(1).split(", ")]
        fixture_values = [float(fixture[axis]) for axis in "xyz"]
        expect(all(w == f for w, f in zip(wrapper, fixture_values)),
               f"the wrapper is the fixture: {fixture}")
        expect(all(w + o == 0.0 for w, o in zip(wrapper, offset)),
               f"and the offset cancels it exactly: {fixture}")
    # A placeholder in chest (no glbUrl) is drawn ON the fixture and never
    # shifted: its offset is the zero default, which is omitted.
    text, needed = scene_of(without := [{key: value for key, value in good.items()
                                         if key not in ("glbUrl", "polemosNodeId")}], "a board")
    expect('asset = "MISSING.glb"' in text and needed == [], "a model with no file is visible")
    expect("has no glbUrl" in text, "and says why")
    expect("offset" not in text, "a placeholder keeps the zero offset, unwritten")

    # --- Chest ids are arbitrary strings; midori's node ids are not ------
    expect(node_id_of("a b") == "a-b", "a space becomes a hyphen")
    expect(node_id_of("ModelA") == "modela", "capitals are lowered")
    expect(node_id_of("1f2e3d4c-5a6b-7c8d") == "1f2e3d4c-5a6b-7c8d", "a UUID survives")
    expect(node_id_of("  ") == "model", "an empty slug falls back")
    expect(node_id_of("a---b") == "a-b", "runs of separators collapse to one hyphen")
    hostile = [
        {**sample()[1], "id": "a b"},
        {**sample()[2], "id": "ModelB"},
    ]
    text, _ = scene_of(hostile, "a board")
    generated = re.findall(r'^id = "([^"]+)"$', text, re.M)
    node_ids = [name for name in generated if name not in {"chest-board", "a board"}]
    for name in node_ids:
        expect(bool(NODE_ID.match(name)), f"the importer emitted `{name}`, which the parser refuses")

    # --- The scene: a node per model, backgrounds first, and its files ----
    text, needed = scene_of(sample(), "a board")
    expect(text.count('kind = "model.gltf"') == 3, "one node per model")
    expect(text.index('id = "enclosure"') < text.index('id = "pump-a"'), "backgrounds first")
    expect('asset = "tank.glb"' in text, "the URL's basename is the asset")
    expect(needed == ["https://chest.example/models/tank.glb", "https://chest.example/models/pump.glb", "https://chest.example/models/pump.glb"], f"the URLs are reported: {needed}")
    expect("rotate = [0.0, 1.5707963, 0.0]" in text, "a model's turn is written")

    # --- The measured run-time state -------------------------------------
    synthetic = reference_of(sample_reference())
    expect(synthetic["accent"] == "#4091ff", f"a CSS triple becomes the accent: {synthetic['accent']}")
    expect(synthetic["background"] == "#101828", "and so does the background")
    expect(hex_of_rgb("255 255 255", "x") == "#ffffff", "255 stays ff")
    expect(hex_of_rgb("0 0 0", "x") == "#000000", "0 becomes 00")
    text, _ = scene_of(sample(), "a board", reference_state=synthetic)
    expect("width = 1600\nheight = 720" in text, "the measured viewport sizes the window")
    expect('background = "#101828"' in text, "the measured background is the window's")
    expect("fov = 38.0" in text, "the measured fov is the camera's")
    expect("position = [4.5, 6.0, -9.0]" in text and "look_at = [0.25, 0.5, 3.0]" in text,
           "the measured camera stands where it stood")
    expect('accent = "#4091ff"' in text, "the measured accent is on every managed role")
    # The board says `holographic` + two `native`; the state says `holo` + two
    # dark materials, so the scene wears the *measured* roles: `native` is not
    # reachable through a measured state at all (every material has a kind).
    expect('material = "holographic"' in text and text.count('material = "machine"') == 2,
           "the measured roles are the scene's roles, not the board's")
    expect('material = "native"' not in text, "a measured state resolves every role")
    expect(text.count('accent = "#4091ff"') == 3, "all three measured roles are managed")

    # --- The measured camera and lights ----------------------------------
    # Tone mapping and exposure are the measured ones, spelled the way the
    # scene spells them, and the panel's lights are this file's lights.
    expect('tonemapping = "aces"' in text, "ACESFilmicToneMapping is the scene's `aces`")
    expect("exposure = 1.15" in text, "the measured exposure is written unchanged")
    expect('lights = "scene"' in text, "a state with lights turns the engine's default off")
    # Three lights measured, but only two can be drawn: `light-hemisphere-2` is
    # a comment. The node ids count position in the whole array, so the
    # directional light is `-1` although it is the second drawable one.
    expect(text.count('id = "light-ambient-0"') == 1, "the ambient light is a node")
    expect(text.count('id = "light-directional-1"') == 1, "so is the directional light")
    expect('id = "light-hemisphere-2"' not in text, "a hemisphere light is not a node")
    expect('kind = "light.ambient"' in text and 'kind = "light.directional"' in text,
           "each light names the kind the plugin owns")
    expect(text.count('kind = "light.') == 3,
           "exactly the two drawable lights and the environment are nodes")
    # The hemisphere light is reported where it stood, with its own numbers.
    hemisphere = [line for line in text.splitlines() if line.startswith("# not drawn:")]
    expect(len(hemisphere) == 1, f"one `not drawn` line: {hemisphere}")
    expect("#b0c4de" in hemisphere[0] and "#3a3a4a" in hemisphere[0]
           and "intensity 0.2" in hemisphere[0], f"and it names sky, ground and intensity: {hemisphere}")
    expect("hemisphere light" in hemisphere[0] and "has none" in hemisphere[0],
           "and says the engine has no such light")
    # The directional light's transform is the measured position, term for term,
    # and its config points where it pointed.
    expect("x = 87.75526976624258\ny = 53.40992351651496\nz = -62.01929295158092" in text,
           "the directional light stands at its measured position")
    expect("look_at = [8.698803901672363, 0.0, 16.967491149902344]" in text,
           "and points at its measured target")
    expect('color = "#d3ddf1"' in text and "intensity = 0.5" in text,
           "with its measured colour and intensity")
    expect("shadows = true" in text and "shadows = false" not in text,
           "castShadow true becomes `shadows = true`")
    expect('color = "#ffffff"' in text and "intensity = 0.4" in text,
           "the ambient light's colour and intensity")
    expect("look_at" not in text.split('id = "light-ambient-0"')[1].split("[[nodes]]")[0],
           "an ambient light has no aim")
    # The environment is a node of its own, with the measured intensity.
    expect('id = "light-environment"' in text and 'kind = "light.environment"' in text,
           "the environment is a node")
    expect('preset = "studio"' in text and "intensity = 1.0" in text,
           "with the studio preset and the measured intensity")
    # Lights come before every model, and are not counted as models.
    expect(text.index('id = "light-ambient-0"') < text.index('id = "enclosure"'),
           "lights stand before the models")
    expect(text.count('kind = "model.gltf"') == 3, "three models, no more")
    # The order is the panel's: ambient, directional, then environment.
    expect(text.index('id = "light-ambient-0"') < text.index('id = "light-directional-1"')
           < text.index('id = "light-environment"'),
           "the lights keep the order the panel had them in")
    # `castShadow: false` reaches the scene as false, not as an absent key.
    unlit = sample_reference()
    unlit["lights"][1]["castShadow"] = False
    text_unlit, _ = scene_of(sample(), "a board", reference_state=reference_of(unlit))
    expect("shadows = false" in text_unlit, "castShadow false becomes `shadows = false`")
    # A panel with no lights and no environment says nothing about lights: the
    # engine's own stands.
    bare = sample_reference()
    del bare["lights"]
    bare["environment"] = {"present": False}
    text_bare, _ = scene_of(sample(), "a board", reference_state=reference_of(bare))
    expect('lights = "scene"' not in text_bare and 'kind = "light.' not in text_bare,
           "no measured lights leaves the engine's default light standing")
    expect('tonemapping = "aces"' in text_bare,
           "but the measured tone mapping is still written")
    expect(text_bare.count("not drawn") == 0, "and nothing was skipped")
    empty = {**bare, "lights": []}
    expect('lights = "scene"' not in scene_of(sample(), "a board",
                                              reference_state=reference_of(empty))[0],
           "an empty lights array is the same as none")
    # A NoToneMapping panel, and the environment present alone, each on its own.
    flat = sample_reference()
    flat["rendering"]["toneMapping"] = "NoToneMapping"
    flat["lights"] = []
    text_flat, _ = scene_of(sample(), "a board", reference_state=reference_of(flat))
    expect('tonemapping = "none"' in text_flat, "NoToneMapping is the scene's `none`")
    expect('lights = "scene"' in text_flat and 'id = "light-environment"' in text_flat,
           "an environment alone still turns the default off")
    # The measured state wins over chest's own scene_configs row, and over the
    # board's own numbers, for every fact it carries.
    row = {"camera_fov": 42.0, "camera_position_x": 9.0, "camera_position_y": 12.0,
           "camera_position_z": -20.0, "camera_target_x": 14.0, "camera_target_y": 1.5,
           "camera_target_z": 20.0, "background_color": "#0a0a0f", "holo_time_scale": 1.0}
    text, _ = scene_of(sample(), "a board", chest_scene=row, reference_state=synthetic)
    expect("fov = 38.0" in text and "#0a0a0f" not in text,
           "the measured camera and background beat the row")
    expect("time_scale = 1.0" in text, "but the row's beam knob still reaches the holographic role")
    # The measured placement is the rig's own shift, whatever it is — the
    # measured rig may be the zero of an un-shifted placeholder.
    shifted = sample_reference()
    shifted["models"][1]["rig"] = [0.25, -1.5, 2.0]
    shifted["models"][1]["wrapper"] = [1.0, 2.0, 3.0]
    shifted["models"][2]["scale"] = [0.5, 0.5, 0.5]
    text, _ = scene_of(sample(), "a board", reference_state=reference_of(shifted))
    expect("x = 1.0\ny = 2.0\nz = 3.0" in text, "the measured wrapper is the node's transform")
    expect("offset = [0.25, -1.5, 2.0]" in text, "the measured rig is the offset, unsign-flipped")
    expect("scale = 0.5" in text, "the measured uniform scale is the node's scale")
    # The measured material a mesh wore, and the role it becomes: held to
    # itself, kind by kind — a housing must stay a housing. (A mutated table
    # once passed every assertion here and was caught only by a pixel lane.)
    for measured, role in (("shell-dark", "shell"), ("machinery-dark", "machine"),
                           ("clay-dark", "machine"), ("holo", "holographic")):
        worn = sample_reference()
        for model in worn["models"]:
            model["materials"] = [{"kind": measured}]
        text, _ = scene_of(sample(), "a board", reference_state=reference_of(worn))
        found = re.findall(r'^material = "([a-z]+)"$', text, re.M)
        expect(found == [role] * 3,
               f"three meshes measured `{measured}` are three nodes dressed `{role}`: {found}")
    # …and the committed scene itself was drawn from the committed state:
    # every enclosure the browser measured as glass is a shell in the file.
    #
    # Both documents are the customer's board, and they are not in the tree any
    # more: `scenes/chest-real` moved to `MIDORI_PARITY_CORPUS` (default: the
    # development host's /mnt/work/midori-parity-corpus) for the published
    # release. The two checks are skipped when it is not here — and they say
    # so, naming both paths and the way back, because a check that stops
    # running without saying it is how a green gate stops meaning anything.
    # Restore the corpus and they run again.
    root = Path(__file__).resolve().parent.parent
    committed_state_path = root / "scenes/chest-real/reference-state.json"
    committed_scene_path = root / "scenes/chest-real/corridor.toml"
    if committed_state_path.is_file() and committed_scene_path.is_file():
        committed_state = json.loads(committed_state_path.read_text(encoding="utf-8"))
        committed_scene = committed_scene_path.read_text(encoding="utf-8")
        glass = sum(1 for model in committed_state["models"]
                    if any(material.get("kind") == "shell-dark" for material in model["materials"]))
        expect(glass == 6 and committed_scene.count('material = "shell"') == 6,
               "the six enclosures the browser measured as glass are six shells in the committed scene")
        expect(committed_scene.count('material = "holographic"') == 1,
               "and the one holographic station is the one node measured `holo`")
    else:
        print(
            "chest-scene selftest: 2 assertions SKIPPED — scenes/chest-real is archived; "
            "python3 tools/parity_corpus.py --restore runs them again",
            file=sys.stderr,
        )
    # Without a viewport the window keeps its default, and no reference at all
    # leaves the old behaviour intact.
    no_viewport = sample_reference()
    del no_viewport["viewport"]
    text, _ = scene_of(sample(), "a board", reference_state=reference_of(no_viewport))
    expect(f"width = {WINDOW_WIDTH}\nheight = {WINDOW_HEIGHT}" in text,
           "no measured viewport keeps 1280x720")
    text, _ = scene_of(sample(), "a board", chest_scene=row)
    expect("fov = 42.0" in text and "position = [9.0, 12.0, -20.0]" in text
           and 'background = "#0a0a0f"' in text,
           "--scene-config alone still frames the scene")
    expect('accent = "#4091ff"' in text, "and the derived board has the default accent")
    for value in ("0.75", None, True):
        row_with = {**row, "holo_time_scale": value}
        expect("holo_time_scale" in _refuses(
            lambda: scene_of(sample(), "a board", chest_scene=row_with),
            f"holo_time_scale {value!r}"), f"holo_time_scale {value!r} is refused by name")

    # --- Refusals: a measured state that does not say what ran -----------
    def broken(mutate) -> str:
        state = sample_reference()
        mutate(state)
        return _refuses(lambda: reference_of(state), "a broken measured state")

    def unmatched(mutate) -> str:
        """A good state that no longer matches the board it will be joined to."""
        state = sample_reference()
        mutate(state)
        return _refuses(lambda: scene_of(sample(), "a board",
                                         reference_state=reference_of(state)),
                        "a state that does not match the board")

    expect("no `id`" in broken(lambda s: s["models"][1].pop("id")),
           "a measured entry with no id is refused")
    expect("no `id`" in broken(lambda s: s["models"][1].update(id="")),
           "a measured entry with an empty id is refused")
    expect("two models" in broken(lambda s: s["models"][2].update(id=s["models"][1]["id"])),
           "two measured models that collide on one node are refused")
    expect("not in the measured state" in unmatched(lambda s: s["models"].pop(2)),
           "a board model the state does not mention is refused")
    expect("does not have" in unmatched(lambda s: s["models"].append(
        {**s["models"][0], "id": "a stray"})),
           "a measured model the board does not have is refused")
    expect("kind" in broken(lambda s: s["models"][0]["materials"][0].update(kind="iridescent")),
           "an unknown material kind is refused")
    expect("kind" in broken(lambda s: s["models"][0]["materials"].__setitem__(
        0, {"type": "MeshPhysicalMaterial"})), "a material with no kind is refused")
    expect("different kinds" in broken(lambda s: s["models"][0]["materials"].append(
        {"kind": "machinery-dark"})), "one model with two kinds is refused")
    expect("uniform" in broken(lambda s: s["models"][1].update(scale=[1.0, 2.0, 1.0])),
           "a non-uniform measured scale is refused")
    expect("positive" in broken(lambda s: s["models"][1].update(scale=[0, 0, 0])),
           "a measured scale of zero is refused")
    for bad in ("64 145 300", "4091ff", "#4091ff", "64, 145, 255", "64 145", "64.0 145 255", 255):
        expect("primary" in broken(lambda s: s["theme"].update(primary=bad)),
               f"a bad primary {bad!r} is refused by name")
    expect("background" in broken(lambda s: s["theme"].update(background="")),
           "a bad background is refused by name")
    expect("channel 256" in broken(lambda s: s["theme"].update(background="0 0 256")),
           "a channel above 255 is named in the refusal")
    expect("primary" in broken(lambda s: s["theme"].pop("primary")),
           "a theme with no primary is refused")
    expect("camera" in broken(lambda s: s.pop("camera")), "a state with no camera is refused")
    expect("fov" in broken(lambda s: s["camera"].pop("fov")), "a camera with no fov is refused")
    expect("between 0 and 180" in broken(lambda s: s["camera"].update(fov=0)),
           "an fov of 0 is refused")
    expect("not 3 numbers" in broken(lambda s: s["camera"].update(position=[1.0, 2.0])),
           "a two-axis camera position is refused")
    expect("finite" in broken(lambda s: s["camera"].update(position=[1.0, float("nan"), 0.0])),
           "a NaN in the camera is refused")
    expect("models" in broken(lambda s: s.update(models=[])), "an empty models list is refused")
    expect("models" in broken(lambda s: s.pop("models")), "a state with no models is refused")
    expect("wrapper" in broken(lambda s: s["models"][0].pop("wrapper")),
           "a model with no wrapper is refused")
    # A viewport that is not two positive integers does not fail the export —
    # it falls back to the window default and says so on stderr, because the
    # camera and the lights are still worth having.
    for bad_viewport, named in (({"width": 0, "height": 720}, "width"),
                                ({"width": 1440, "height": 720.5}, "height"),
                                ({"width": 1440}, "height"),
                                ("1440x904", "width")):
        state = sample_reference()
        state["viewport"] = bad_viewport
        fallen = reference_of(state)
        expect(fallen["viewport"] is None, f"viewport {bad_viewport!r} falls back to the default")
        expect(named in fallen["viewport_note"] and "1280x720" in fallen["viewport_note"],
               f"and the note names `{named}` and the default: {fallen['viewport_note']}")
    expect(reference_of({**sample_reference(), "viewport": None})["viewport_note"] is not None,
           "a state with no viewport at all also says the window is the default")
    expect(reference_of(sample_reference())["viewport_note"] is None,
           "a usable viewport says nothing about a fallback")
    expect(reference_of(sample_reference())["viewport"] == (1600, 720),
           "and the measured size is what the window gets")

    # --- Refusals: a measured light the scene cannot draw ---------------
    # A light this tool does not understand is named, never skipped: the panel
    # would look different and nothing in the file would say why.
    expect("type 'point'" in broken(lambda s: s["lights"].append(
        {"type": "point", "color": "ffffff", "intensity": 1.0})),
        "a point light is refused by name")
    expect("not one of" in broken(lambda s: s["lights"].append({"type": "spot"})),
        "an unknown light type is refused")
    expect("not an array" in broken(lambda s: s.update(lights={"type": "ambient"})),
        "a lights field that is not an array is refused")
    expect("has no `target`" in broken(lambda s: s["lights"][1].pop("target")),
        "a directional light with no target is refused by name")
    expect("has no `position`" in broken(lambda s: s["lights"][1].pop("position")),
        "a directional light with no position is refused")
    expect("has no `castShadow`" in broken(lambda s: s["lights"][1].pop("castShadow")),
        "a directional light that does not say whether it casts is refused")
    expect("not a boolean" in broken(lambda s: s["lights"][1].update(castShadow="yes")),
        "a non-boolean castShadow is refused")
    expect("has no `color`" in broken(lambda s: s["lights"][0].pop("color")),
        "a light with no colour is refused")
    expect("not six hexadecimal digits" in broken(
        lambda s: s["lights"][0].update(color="#ffffff")),
        "a colour with a hash is refused (three.js writes it without one)")
    expect("negative" in broken(lambda s: s["lights"][0].update(intensity=-0.1)),
        "a negative intensity is refused")
    expect("not a number" in broken(lambda s: s["lights"][0].update(intensity="0.4")),
        "a string intensity is refused")
    expect("finite" in broken(lambda s: s["lights"][0].update(intensity=float("inf"))),
        "an infinite intensity is refused")
    expect("has no `intensity`" in broken(lambda s: s["lights"][0].pop("intensity")),
        "a light with no intensity is refused")
    expect("has no `sky`" in broken(lambda s: s["lights"][2].pop("sky")),
        "a hemisphere light with no sky colour is refused")
    expect("has no `ground`" in broken(lambda s: s["lights"][2].pop("ground")),
        "a hemisphere light with no ground colour is refused")

    # --- Refusals: tone mapping, exposure, the environment --------------
    expect("toneMapping is 'ReinhardToneMapping'" in broken(
        lambda s: s["rendering"].update(toneMapping="ReinhardToneMapping")),
        "a tone mapping this scene cannot spell is refused by name")
    expect("NoToneMapping" in broken(lambda s: s["rendering"].update(toneMapping="no")),
        "and the refusal lists what it does understand")
    expect("has no `toneMapping`" in broken(lambda s: s["rendering"].pop("toneMapping")),
        "a rendering with no tone mapping is refused")
    expect("has no `exposure`" in broken(lambda s: s["rendering"].pop("exposure")),
        "a rendering with no exposure is refused")
    expect("blackens" in broken(lambda s: s["rendering"].update(exposure=0)),
        "an exposure of 0 is refused")
    expect("negative" in broken(lambda s: s["rendering"].update(exposure=-1)),
        "a negative exposure is refused")
    expect("has no `rendering`" in broken(lambda s: s.pop("rendering")),
        "a state with no rendering at all is refused")
    expect("has no `environment`" in broken(lambda s: s.pop("environment")),
        "a state with no environment is refused")
    expect("has no `present`" in broken(lambda s: s["environment"].pop("present")),
        "an environment that does not say whether it is present is refused")
    expect("has no `intensity`" in broken(lambda s: s["environment"].pop("intensity")),
        "a present environment with no intensity is refused")
    expect("not a boolean" in broken(lambda s: s["environment"].update(present="yes")),
        "a non-boolean present is refused")
    # Not drawn is not the same as not validated: the numbers are still checked.
    absent_environment = sample_reference()
    absent_environment["environment"] = {"present": False}
    text_absent, _ = scene_of(sample(), "a board",
                              reference_state=reference_of(absent_environment))
    expect('id = "light-environment"' not in text_absent,
           "an environment that is not present writes no node")

    print(f"chest-scene selftest: {checks} assertions passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
