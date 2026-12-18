# Architecture

The workspace is a stack of crates with one direction of knowledge. Each layer
may know the layers below it and nothing above.

## What each crate may know

| Crate | Owns | Must not |
| --- | --- | --- |
| `midori-scene` | The envelope: schema, id, window, camera, nodes | Know a kind; depend on Bevy |
| `midori-plugin` | Manifest, registry, `ScenePlugin`, dispatcher | Name an official kind |
| `midori-engine` | Bevy wiring: mount, cameras, the report | Hold kind-specific logic |
| `midori-cli` | Argument parsing and exit codes; logic in `src/lib.rs` | Own rendering behaviour |
| `midori-mcp` | The verbs and the wire adapter | Know about frames or windows |
| `midori-audio` | The audio master clock and the video pacer | Depend on a device |
| `packages/*` | The official kinds | Depend on the engine, the CLI, the scene crate, or each other |

`midori-scene` depends on `serde`, `thiserror` and `toml` and on nothing else.
That is why the envelope can be parsed and checked anywhere — a build script, a
content pipeline, a browser — and why "a scene is a configuration document" is a
property of the crate graph and not an aspiration.

`packages/*` depend on `midori-plugin` and Bevy, plus the crates the contract's
config types are built on. The root crate's tests read every plugin's manifest
with a TOML parser and fail on anything outside that list, so a plugin that
reaches for the engine is a red test rather than a review comment.

The root crate re-exports the layers and assembles the official registry in
`official_plugins()`. It is the one dependency an application needs.

## Why the engine holds no kind

The engine reads a document, mounts every node through the plugin that owns its
kind, spawns a camera and reports what went wrong. It never looks at a node's
`config`, and it names no kind.

That is enforced, not merely intended. A test in the root crate scans the
sources of `midori-scene`, `midori-plugin` and `midori-engine` for a string
literal beginning a known namespace (`"ui.`, `"light.` …) and fails if one
appears. The scanner reads Rust properly — ordinary and raw strings, characters,
nested block comments — so a literal hidden in a comment or split across lines is
still found, and a file it cannot read is itself a failure. A second test asserts
the registry's kind-and-owner table exactly, including that each kind has one
owner, so adding a kind without a plugin is red too.

The reason is not purity. Every capability that lives in the engine is a
capability a third-party plugin cannot replace, and the second rendering path
that a special case creates is the one that drifts. The engine's job is the part
that is the same for every kind: the envelope, the attachment, the camera and the
report.

## The pipeline, document to entities

1. `midori-scene` parses the TOML and checks the envelope: schema, ids, kinds,
   finite transforms, the camera's numbers. `midori validate` reports those and
   each plugin's own checks.
2. `midori-engine::mount_into_world` spawns a scene root carrying a `Transform`
   and `Visibility` of its own, because a sprite propagates its transform to its
   parent and Bevy warns about a parent that has none; then
   `midori-plugin::mount_nodes` walks the tree.
3. For each node the dispatcher finds the plugin that owns its kind, reads the
   kind's `space`, and decides the attachment: `ChildOf` for a world node or an
   interface node inside an interface; a bare spawn for an interface node whose
   parent is not one; a refusal for a world node inside an interface.
4. It spawns the node entity with `SceneNodeRef` (id, kind, owning plugin) and
   `SceneParent` (where the document wrote it), and inserts the `Transform` — the
   declared one, or the identity for a world node.
5. It calls the plugin's `mount` with the node and a `MountCtx`. The plugin adds
   components and may spawn children; unless it takes over child mounting, its
   scene children are mounted the same way once it returns.
6. Errors are collected rather than thrown. A refused node takes its subtree with
   it, the siblings carry on, and the report reaches `SceneReport` — which is what
   `validate` prints and what a still's exit code is decided from.

A scene shown while it is edited is not patched towards the new document.
`reconcile_into_world` walks the shown tree and the new one together and changes
only what the edit changed: an untouched subtree is left alone, a node that moved
has its transform set, a node whose config changed is offered to its plugin for
`refresh` in place, and anything else is unmounted and mounted again.

## Two clocks

Two clock resources live in the contract, because two plugins may both need them
and plugins may not depend on each other.

`SceneClock::seconds` is scene time. `SceneFrame::number` is a count of rendered
frames. Both are advanced by the application that shows the scene: the windowed
lane advances the clock by each frame's own delta and the frame counter by
exactly one; a still lane sets both — `--at 3` is second three, converted to a
frame number by the document's `frame_rate` — and freezes them.

**Anything that decides what a scene looks like at a moment reads the scene
clock.** Animation tracks, an orbiting camera, a particle field's motion: all of
them ask `SceneClock`, which is why `render --at 2` gives the picture of second
two however many frames the software rasteriser needed to get there, and why two
runs of the same scene compare.

**Anything that measures this machine reads wall time.** `Time::delta_secs()` is
the gap between two frames on this host, and the particle budget is computed from
it, because the budget is a question about the machine and not about the scene.
The frame profiler times frames with a wall clock for the same reason. A plugin
that reads both is a design and not a bug — `midori-particles` does, one half for
each question — but which half is which is written down at the call site.

See also: [plugins](plugins.md) · [verification](verification.md)
