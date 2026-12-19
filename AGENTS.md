# AGENTS.md — midori invariants

> The workspace-wide rules live outside this repository. This file records only
> what is specific to midori and must be read before changing it.

## What this repository is

1. **A scene is a configuration file.** One scene is one versioned TOML document
   (JSON for data, glTF for geometry). Building a scene means writing
   configuration; Bevy draws it. No scene is ever written as hand-rolled Rust.
2. **Everything new is a plugin.** A plugin is an akivili manifest (schema 1)
   plus one idea: the plugin is the interpreter of part of the fixed scene
   configuration. It declares which node kinds it owns, and every node of those
   kinds is handed to it. A new capability is a new plugin, never a branch in
   the engine. The official features are plugins too; the engine gets no
   special cases.

## Crate boundaries

| Crate | Owns | Must not |
| --- | --- | --- |
| `midori-scene` | The envelope: schema, id, window, camera, node tree, each node raw `config` | Know any kind, depend on Bevy |
| `midori-plugin` | Manifest, registry, `ScenePlugin` trait, dispatcher | Mention an official kind anywhere |
| `midori-engine` | Bevy wiring: mount the tree, spawn cameras, expose the report | Contain kind-specific logic |
| `midori-cli` | Argument parsing and exit codes; the logic lives in `src/lib.rs` | Own rendering behaviour |
| `packages/*` | Official kinds | Depend on the engine, the CLI, the scene crate, or each other |
| `midori-anim-core` | The animation maths: curves, slerp, state-machine weights | Depend on Bevy except behind its optional `bevy` feature, so it compiles on `wasm32-wasip2` (`tools/wasip2_closure.py` is the gate) |

Both middle rows are enforced mechanically by tests in the root crate. If you
find yourself needing an exception, the design is wrong, not the test.

The node envelope keys are exactly `id`, `kind`, `transform`, `config` and
`children`. Anything else is rejected, so a typo can never be read as plugin
configuration and plugin configuration can never shadow the envelope.

## Two spaces

A kind declares a `space` in its manifest, defaulting to `world`. World nodes
are placed by `[nodes.transform]` and inherit from their parent. Interface nodes
are placed by layout. The dispatcher decides the attachment from the space alone;
the rules live in the module documentation of `packages/midori-plugin/src/mount.rs`.
An interface node whose parent is not an interface is promoted to a UI root, and
a world node nested inside an interface is refused.

**A plugin must never overwrite the `Transform` the dispatcher set.** Writing
`Transform::from_scale(..)` on a node silently clears its translation, and every
model in the scene then stands at the origin. Scale belongs on the child entity
that carries the asset; translation belongs to the node.

## Two clocks

`SceneClock` is scene time and is what every reproducible decision reads: tracks,
orbits, stills at `--at N`. `Time::delta_secs()` is wall time and is only for
measuring this machine (the particle budget, the frame profiler). A single plugin
reading both is a design, not a bug — but say which half you are changing.

## Verification

`just gate` is the fast half: `cargo fmt --check`, `cargo clippy --workspace
--all-targets -- -D warnings`, `cargo test --workspace`, `cargo deny check
licenses bans sources`, and the self-tests of the tools under `tools/`.

`just verify` is the slow half: the real binary under Xvfb and software Vulkan,
driving the lanes listed in `tools/verify.py`. Every lane there starts a process
tree and must reap it.

Rules that were learned the hard way:

- **A unit test cannot see a pixel.** Deadlocks, an unrendered UI node, and a
  screenshot taken before the pipeline finished compiling are invisible to
  `cargo test`. Anything that touches rendering, mounting or plugins must re-run
  `just still`.
- **Every check needs a negative control.** A check that cannot fail guards
  nothing. When you add one, mutate the thing it watches and watch it go red.
- **A scene with two instances catches what one cannot.** Two models in two
  colours at two positions is the scene that shows a plugin dropping the
  translation the dispatcher set.
- **Never let a scene document go unread.** `tools/scenes_validate.py` runs
  `midori validate` over every document under `scenes/` and `packages/midori-web/scenes/`,
  so no example can rot.
- **A flaky lane is not fixed by a bigger timeout.** Ask why it is slow first. A
  re-run that passes is not evidence.
- **Measure in a separate target directory.** Cross-contaminated artifacts have
  produced false green runs before.

## Bevy facts worth not rediscovering

- A UI root is a `Node` with no `ChildOf`. A `Node` under a non-UI parent is
  never laid out and never drawn.
- Never hold the standard-stream locks during a run: Bevy logs from other
  threads, and a system that blocks on the lock stalls the scheduler for good.
- `PipelineCache` exists only in the render sub-app world. A system in the main
  world that asks for it gets nothing. Decide that rendering is idle from a
  system in the render world.
- Do not screenshot "frame N" as a proxy for readiness. Pipeline compilation is
  timed by the wall clock, not by frame count. Wait for two consecutive frames
  with nothing left to compile.
- The asset root is the directory holding the scene. `AssetServer` refuses
  absolute paths outside that root, so world-space models must sit inside the
  scene directory.
- `Assets<StandardMaterial>` does not exist in a bare app. Take it as an
  `Option` and skip only the look that needs it.
- Fonts are files, not family names. The bundled font has no CJK glyphs; a scene
  that needs them must ship its own font file and name it with `font_file`.
- In the windowed lane a scene plugin must be added after the platform plugins,
  or its `build` cannot see the asset server.
- `AmbientLight` on anything other than the camera does not reach ordinary
  meshes; the global ambient slot is what the shader reads. A scene that places
  its own lamps therefore needs the engine to clear that slot.
- A direction light changed at run time must be remounted, not edited in place:
  editing the component updates the transform but the picture keeps the old
  lighting for several frames.
- An environment map only reaches the picture when it hangs on the camera.
- `save_to_disk` reports failure only in a log line. Write the still yourself, to
  a temporary file in the same directory, then rename it — otherwise a failed
  encode leaves a zero-byte file that looks like a picture.

## Licence boundary

The repository licence is SySL 1.0 (`LICENSE`).

- No AGPL, GPL or LGPL runtime dependency: `deny.toml` holds the allow-list and
  `just licenses` is the judge.
- Codec cores are not written here. If one is ever added it must be an open
  algorithm, pure Rust preferred (AV1 via `rav1e` and the like). H.264, H.265 and
  AAC are refused outright.

## Commits and branches

- Author is 伊欧 `<langyo.china@gmail.com>`. Commits made by an agent carry an
  extra `Co-authored-by: demiurge <demiurge@celestia.world>` trailer.
- `master` is the trunk and only moves by pull request and squash merge.
- Subjects are one English sentence with a gitmoji prefix. Design documents live
  in pull-request descriptions, not in the tree.
- Dependency declarations are two-part (`^1`, `^0.1`); no three-part versions,
  no `~` ranges, no `^*`, no `*`, no `latest`.

## Building

The workspace builds on the host. It needs a Vulkan driver to render (the
software Vulkan driver `lavapipe` is enough) but no display server: the headless
lane renders into a texture. Tests never open a window.

The parity corpus against three.js is not in the published tree; the scenes that
used it are skipped by `tools/verify.py` with the reason printed. Restore it with
`python3 tools/parity_corpus.py --restore`.
