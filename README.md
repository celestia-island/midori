<p align="center"><img src="https://raw.githubusercontent.com/celestia-island/celestia-island.github.io/main/res/logos/midori.webp" alt="Midori" width="180"/></p>

<h1 align="center">Midori</h1>

<div align="center">
<strong>A scene engine: scenes are configuration files, plugins interpret them, Bevy renders them</strong>
</div>

<br />

<div align="center">

[![CI](https://img.shields.io/github/actions/workflow/status/celestia-island/midori/ci.yml?label=CI)](https://github.com/celestia-island/midori/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-midori.docs.celestia.world-blue)](https://midori.docs.celestia.world)
[![License: SySL 1.0](https://img.shields.io/badge/license-SySL%201.0-blue)](LICENSE)

</div>

<br />

<div align="center">

**English** · [简体中文](docs/zh-Hans/README.md) · [繁體中文](docs/zh-Hant/README.md) · [日本語](docs/ja/README.md) · [한국어](docs/ko/README.md) · [Français](docs/fr/README.md) · [Español](docs/es/README.md) · [Русский](docs/ru/README.md) · [العربية](docs/ar/README.md)

</div>

A scene is one TOML document. It names nodes; every node says what kind of thing
it is; the plugin that owns that kind reads the configuration written on the node
and draws it with [Bevy](https://bevyengine.org/). The engine reads the envelope,
finds the plugin, and hands the node over — it never learns what a model, a lamp
or a text label is.

So adding a capability does not mean editing the engine. It means adding a
plugin: a manifest that declares which node kinds it interprets, and a type that
reads those nodes. Official features are plugins too; the engine gets no special
cases.

## A scene, in full

```toml
schema = 1
id = "hello"

[window]
title = "midori — hello"
width = 1280
height = 720
background = "#0b1020"

[[nodes]]
id = "root"
kind = "ui.node"
[nodes.config]
width = "100%"
height = "100%"
direction = "column"
align = "center"
justify = "center"

  [[nodes.children]]
  id = "title"
  kind = "ui.text"
  [nodes.children.config]
  text = "Nothing here was laid out in Rust."
  size = 48
  color = "#e6edf3"
```

The envelope keys of a node are exactly `id`, `kind`, `transform` and `config`
(plus `children`). Anything else is rejected, so a typo can never be mistaken for
plugin configuration — and plugin configuration can never shadow the envelope.

## What ships

| Layer | Crates |
| --- | --- |
| Contract | `midori-scene` (the document envelope), `midori-plugin` (manifest, registry, dispatcher) |
| Runtime | `midori-engine` (Bevy wiring), `midori-cli` (the `midori` binary), `midori-audio` (audio clock), `midori-mcp` (object-level protocol) |
| Official plugins | `midori-ui`, `midori-shape`, `midori-model`, `midori-light`, `midori-anim`, `midori-sound`, `midori-physics`, `midori-particles` |

Eight plugins interpret twenty-two node kinds: `ui.node`, `ui.text`, `shape.rect`,
`model.gltf`, the eight `light.*` kinds, `anim.track`, `anim.vector`, `anim.rotation`, `anim.morph`, `anim.fsm`, `sound.wav`,
`sound.bus`, `physics.world`, `physics.body` and `particles.field`.

## Quick start

```bash
cargo run -- validate scenes/hello.toml               # parse and check, no window
cargo run -- plugins                                  # the kinds and who owns them
cargo run -- run scenes/hello.toml                    # open a window and drive it
cargo run -- render scenes/hello.toml --out hello.png # a still, no display server
```

`render` draws into a texture instead of a window, so it needs no display server
and no Vulkan surface. Scenes under `scenes/` are the examples; the ones sitting
next to a `*.still.toml` are the ones the test lanes assert pixel by pixel.

## Status

The engine, the plugin contract and the official plugins work: the example
scenes render, an MCP client can edit a running scene object by object, the
audio clock paces frames from real samples, animation tracks are driven by scene
seconds rather than wall time, and the physics lane is bit-reproducible across
runs.

Not there yet, and said plainly: there is no third-party plugin loading at run
time (the official set is compiled in); `midori-mcp` is transport-independent —
the binary serves it on standard input and output, and any other transport is the
host's job; and the GPU compute tiering is stopped rather than shipped. The full
list is in [the documentation](docs/en/README.md).

## Documentation

- [Scene documents](docs/en/scene-document.md) — the TOML schema and what the envelope guarantees
- [Plugins](docs/en/plugins.md) — the manifest, the contract, and the dispatcher rules
- [CLI](docs/en/cli.md) — every subcommand and every exit code
- [MCP](docs/en/mcp.md) — the object-level protocol a client edits a scene through
- [Architecture](docs/en/architecture.md) — what each crate is allowed to know
- [Verification](docs/en/verification.md) — why the stills and the pixel comparisons exist

midori is named after **Midori Saiba** (才羽ミドリ) of the Millennium Game
Development Department in *Blue Archive* — the club the sibling project aris
already represents. If aris is what makes a world exist, midori is what draws it,
and hands the pen to whoever wants to draw their own.

## License

SySL 1.0 — see [LICENSE](LICENSE).
