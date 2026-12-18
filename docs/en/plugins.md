# Plugins

A plugin is the interpreter of part of the fixed scene configuration. It ships a
manifest naming the node kinds it owns, and the engine hands it every node of
those kinds, raw configuration included. Adding a capability is adding a
plugin; the engine does not change.

## The manifest

The file is `akivili.plugin.toml`, an akivili plugin manifest at schema 1, and
the rules are akivili's: `schema` must be `1`, `id` matches `^[a-z0-9][a-z0-9-]*$`
and is unique in a registry, `version` is SemVer, `provider` must not be empty,
and the locale keys of `title_i18n` and `description_i18n` must not be. Keys
this crate does not type — akivili's own `[[resources]]`, `[[agents]]`,
`capabilities` — are kept verbatim rather than rejected, so the manifest stays
loadable by an akivili host.

What midori adds is one section:

```toml
schema = 1
id = "midori-ui"
version = "0.1.0"
provider = "official"
form = "scene.native"

[[scene.kinds]]
kind = "ui.node"
summary = "A flexbox container: size, padding, gap, alignment, background."
space = "interface"
```

A kind declaration carries three fields. `kind` is the name a scene node writes
and needs at least two dot-separated slug segments; `summary` is one sentence
for listings and must not be empty; `space` is `world` or `interface` and
defaults to `world`. The section must name at least one kind, a kind may not
appear twice in one manifest, and two plugins may not claim one kind.

`form` is a closed vocabulary with one entry: `"scene.native"`, a plugin compiled
into the binary. `"wasm.component"` is akivili's dynamic form and is refused
with an explanation — it is the planned path, not a supported one.

## The contract

`ScenePlugin` has two required methods and five with default bodies.

| Method | What it does |
| --- | --- |
| `manifest` | The manifest that names the kinds the plugin owns. |
| `mount` | Renders one node of an owned kind; refuses it with a `MountError`. |
| `refresh` | Applies a changed `config` to the node it stands on, or asks to be mounted again. |
| `build` | Adds the plugin's run-time systems, once, before the scene is mounted. |
| `files` | The node's `(config key, path)` pairs, for a content pipeline. |
| `owns` | Whether the plugin owns a kind, from its manifest. |
| `title` | The plugin's title for a locale, falling back to its description and then its id. |

`mount` runs once per node of a kind the plugin owns. The plugin reads the
node's `config` — refusing the node with a `MountError` when it is wrong — adds
components through `MountCtx::insert`, and may spawn its own entities under the
node with `MountCtx::with_children`. A plugin that never calls `mount_children`
has the node's scene children mounted for it as children of the node entity;
one that calls it takes over, and what it mounted is all that gets mounted.

`refresh` runs when a scene shown while it is being edited has a node whose
`config` changed. The node keeps its entity, its transform and its children; the
plugin replaces what it put there and returns `Refreshed::Applied`, or says
`NeedsMount` and the node is mounted again. The default is `NeedsMount`: always
right, only less steady.

`files` returns the paths exactly as written, relative to the scene's own
directory. Everything a plugin spawns must hang under the node entity: a scene
shown while it is edited is taken out and mounted again after every change, and
what goes out is the node entity and everything below it, so an entity spawned
loose into the world would outlive its node. State that is not an entity — a
voice, a handle, an entry in a resource — is the plugin's to release when its
node goes, through `RemovedComponents<SceneNodeRef>`.

## The two spaces

A kind declares a `space`, and the space alone decides how the dispatcher
attaches a node to its parent.

| node | parent | attached with |
| --- | --- | --- |
| world | world, or the scene root | `ChildOf` — it inherits the transform |
| interface | interface | `ChildOf` — a UI tree inside a UI tree |
| interface | world, or the scene root | nothing: mounted as a UI root |
| world | interface | refused |

The third row is what Bevy requires of a UI tree: its root is a `Node` with no
parent, and a `Node` under anything else is never laid out. The dispatcher lifts
such a node to the top and records where it was written in `SceneParent`. The
fourth row is refused because an interface node has no transform to place a
child by; a `transform` written on one is refused for the same reason.

A refused node does not abort the scene: the error is recorded, the node and
everything written under it are left out, and mounting continues with the
siblings — so an author sees every problem in one pass, and each message says
how much of the document it takes with it.

## The Transform belongs to the dispatcher

The dispatcher writes `[nodes.transform]` onto the node entity, and the identity
when the document writes none. A plugin must not overwrite it: writing
`Transform::from_scale(..)` on the node clears its translation, every model then
stands at the origin, and the picture looks like "only one of them drew". Scale
belongs on the child entity that carries the asset; translation belongs to the
node.

## What a plugin may depend on

An official plugin depends on `midori-plugin` and Bevy, plus the crates the
contract's own config types are built on — `serde`, `thiserror`, and, for the
physics plugin whose job is to run a physics engine, `rapier3d`. It may not
depend on the engine, the CLI, the scene crate, or another plugin. The root
crate's tests read every `packages/*/Cargo.toml` with a TOML parser and enforce
that list: the boundary is a fact rather than a convention.

## The official set

Eight plugins own twenty-two kinds.

| Plugin | Kinds | What it interprets |
| --- | --- | --- |
| `midori-ui` | `ui.node`, `ui.text` | Flexbox containers and text runs, in the interface space. |
| `midori-shape` | `shape.rect` | A filled axis-aligned rectangle, as a Bevy sprite. |
| `midori-model` | `model.gltf` | A glTF asset in world space, tinted or drawn as authored — and one of the file's own animation clips, played against the scene clock. |
| `midori-light` | eight `light.*` kinds | Lamps the scene places itself. |
| `midori-anim` | `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm` | Keyframes on one axis, on all three at once, a whole orientation (slerped), or a morph target's weight — linear, smooth (three.js's cubic spline) or discrete; a timeline of named states. |
| `midori-sound` | `sound.bus`, `sound.wav` | A named group of sounds; a WAV from a moment. |
| `midori-physics` | `physics.world`, `physics.body` | Gravity and step length; a shape with a mass. |
| `midori-particles` | `particles.field` | A particle field that thins out when frames are late. |

The eight are `light.ambient`, `light.directional`, `light.environment`,
`light.headlight`, `light.hemisphere`, `light.point`, `light.rect` and
`light.spot`. Only `ui.node` and `ui.text` declare `space = "interface"`; every
other kind is in world space. `midori plugins` prints this table from the
manifests, and `midori validate` names the owning plugin for each node.

See also: [scene documents](scene-document.md) · [what each crate may know](architecture.md)
