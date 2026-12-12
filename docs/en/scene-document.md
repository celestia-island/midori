# Scene documents

A scene is one TOML document. `midori-scene` owns the envelope: the schema
number, the scene id, an optional window, a camera, offscreen cameras, and a
tree of nodes. What a node *means* belongs to the plugin that owns its kind.

## The document

Exactly six top-level keys; anything else is a parse error naming them.
`schema` and `id` are required, the rest default to absent or empty. `id` is a
slug (`^[a-z0-9][a-z0-9-]*$`). `window` says how the window is created,
`camera` how the scene is looked at, `cameras` names offscreen views, and
`nodes` holds the roots. An empty `nodes` array is an issue rather than a
valid scene — unless the camera declares a skybox, which is a picture alone.

`schema` must be `1`. Any other value is refused with `unsupported schema 2
(this engine speaks schema 1)`: the number is a forward-compatibility tripwire,
so an old engine refuses a newer document rather than ignoring keys it does not
understand.

## The node envelope

```toml
[[nodes]]
id = "left"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
```

Only `id`, `kind`, `transform`, `config` and `children` are allowed. A sixth
key fails the parse with `unknown field … expected one of …`, so a typo can
never be mistaken for plugin configuration, and plugin configuration can never
shadow an envelope key. `config` reaches the plugin exactly as written. `id`
is unique across the tree; `kind` needs at least two dot-separated slug
segments, and the namespace keeps two plugins' kinds apart.

## Transform

`x`, `y` and `z` default to `0.0`. `rotate` is an intrinsic x-y-z Euler
rotation in radians, default `[0, 0, 0]`; `scale` is a non-uniform size,
default `[1, 1, 1]`, where zero and negative values are legal because they
describe hidden and mirrored geometry. Both are omitted from the serialized form
when default, so an older document round-trips unchanged.
A world node always gets a `Transform`, declared or not: an entity without one
is outside the transform hierarchy, so propagation stops at it, everything
below it keeps a zero global transform and draws at the origin, and nothing
logs a word. Interface nodes are the other way round: Bevy's UI positions them,
so a `transform` written on one is refused rather than silently ignored.

## Window and camera

In `[window]`, `title` defaults to the scene id, `width` and `height` to 1280
by 720 logical pixels (both positive), `resizable` to true, and `background`
to Bevy's clear colour as a hex string. `frame_rate` defaults to 60 and does
not pace a running scene: it converts scene seconds into the frame counter
that frame-clocked tracks read. `[camera]` absent means a flat scene.

| Field | Default | Meaning |
| --- | --- | --- |
| `mode` | `"2d"` | `"2d"` or `"3d"`. |
| `fov` | `45.0` | Vertical field of view, degrees, `0..180`. |
| `position`, `look_at` | `[0,0,0]` | A 3D camera may not look at the point it stands on. |
| `tonemapping`, `exposure` | absent | No curve; Bevy's physical-camera exposure. |
| `lights` | `"default"` | `"scene"` places every light, so the engine adds none. |
| `projection`, `orbit` | perspective, absent | Both are explained below. |
| `fog`, `skybox` | absent | Distance fog; a sky behind everything. |

`lights = "default"` adds a 1,500 lux sun and an 80-unit fill to a 3D scene;
`"scene"` adds neither and clears Bevy's global ambient slot, which is the
slot the shader reads. The orthographic form fixes the height and lets the
width follow the aspect ratio, `near` and `far` defaulting to `0.1` and
`100.0`. The orbit form moves the camera from the scene clock, so
`render --at 2` is the picture of second two; `phase_degrees` defaults to
`0.0`. The orbit path is `(r·sinθ, r·sinθ, r·cosθ)`: x and y both take the
sine, which is a circle in the plane `x = y`, not a ring of constant distance.
The quirk is reproduced on purpose — it is what the three.js examples being
measured draw.

```toml
projection = { kind = "orthographic", frustum_height = 50.0 }

[camera.orbit]
radius = 5.0
degrees_per_second = 6.0
```

## Offscreen cameras and assets

`[[cameras]]` mounts cameras that draw the same world into named images instead
of the window. The id is a slug, unique among the entries; `mode` is 3D by
default and a 2D offscreen camera is refused; `fov` defaults to 45 and `width`
and `height` to 256. Fog, tone mapping and exposure come from the main camera
unless the entry says its own. `layers` optionally names 1 to 16 render layers
in `0..=15`, and `render --target side` reads that entry's image at that
entry's own size.

A path in a node's `config` — a model, a font, a sound — is relative to the
directory holding the scene document, not to the working directory. The asset
server refuses an absolute path outside that root, so a scene cannot reach
out of its own directory. `midori pack` copies the files a document names
beside a cooked copy of it, for a machine without the author's directory.

## A complete example

```toml
schema = 1
id = "two"
[window]
width = 640
background = "#0b1020"
[camera]
mode = "3d"
position = [0.0, 1.2, 5.4]
look_at = [0.0, 0.0, 0.0]
tonemapping = "none"
lights = "scene"
[[nodes]]
id = "left"
kind = "model.gltf"
[nodes.transform]
x = -1.5
[nodes.config]
asset = "cube.glb"
color = "#58a6ff"
[[nodes]]
id = "right"
kind = "model.gltf"
[nodes.transform]
x = 1.5
[nodes.config]
asset = "cube.glb"
color = "#f78166"
```

Both cubes stand where `[nodes.transform]` puts them, and `lights = "scene"`
leaves the world lit by nothing the engine added. Which kinds exist, and which
`config` keys mean anything, is the [plugins chapter](plugins.md)'s to say.

See also: [plugins](plugins.md) · [the command line](cli.md)
