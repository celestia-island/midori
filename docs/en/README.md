# The midori manual

midori is a scene engine built on [Bevy](https://bevyengine.org/). A scene is one
TOML document. Every node in it names a kind; the plugin that owns that kind
reads the node's own configuration table and turns it into entities. The engine
reads the envelope, resolves the kind to a plugin, and hands the node over. It
never learns what a model, a lamp or a text label is.

Adding a capability therefore means adding a plugin: a manifest that declares the
kinds it interprets, and a type that reads them. The official features are
plugins too. There is no second path through the engine, and no kind it knows by
name.

## The six chapters

| Chapter | What it answers |
| --- | --- |
| [Scene documents](scene-document.md) | The TOML schema: keys, defaults, transforms, cameras, assets. |
| [Plugins](plugins.md) | The manifest, the contract, the two spaces, the official set. |
| [CLI](cli.md) | Every subcommand, its flags, and every exit code. |
| [MCP](mcp.md) | The object-level protocol a client edits a running scene through. |
| [Architecture](architecture.md) | What each crate is allowed to know, and the two clocks. |
| [Verification](verification.md) | Why the checks have the shape they have: stills, boards, controls. |

## First five minutes

Build the workspace. It needs a Rust toolchain and, to render, a Vulkan driver;
the software driver `lavapipe` is enough.

```bash
cargo build
```

Check a scene without opening anything. `validate` reads the envelope, runs each
plugin's own checks, and prints every node beside the plugin that interpreted it.

```bash
cargo run -p midori-cli -- validate scenes/hello.toml
```

Render a still. `render` draws into a texture rather than a window, so it needs
no display server and no Vulkan surface.

```bash
cargo run -p midori-cli -- render scenes/hello.toml --out hello.png
```

Show a scene in a window and drive it. This is one of the two commands that need
a display.

```bash
cargo run -p midori-cli -- run scenes/hello.toml
```

Ask who owns which kind. `plugins` prints the registry as a table: the kind, the
plugin, and one sentence from that plugin's manifest.

```bash
cargo run -p midori-cli -- plugins
```

## What is not here yet

No third-party plugin is loaded at run time. The manifest declares
`form = "scene.native"`, and every plugin the binary knows is compiled into it;
akivili's WASM-component form is refused with an explanation rather than
half-supported.

`midori-mcp` exposes a verb surface and a protocol adapter, both
transport-independent. The binary serves that surface on its own standard input
and output (`run --serve-mcp`), but the crate ships no other transport: attaching
one is the host's job, and [the protocol chapter](mcp.md) says what it has to
satisfy.

The GPU compute crate is a probe, not a shipping tier. On a machine whose
readback never fires it reports that, instead of falling back to a guess. A
scene's own perspective camera has no `near` or `far`: it uses 0.05 and 5,000.

The parity corpus of three.js examples and the customer board is not in the
published tree. `tools/verify.py` keeps every lane that needs it and reports
those lanes as SKIPPED, naming the missing path and the command that restores it.

See also: [scene documents](scene-document.md) · [the command line](cli.md)
