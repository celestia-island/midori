# The command line

The binary is `midori`. It parses arguments in `packages/midori-cli/src/main.rs` and
does everything else in `packages/midori-cli/src/lib.rs`, where it can be tested
without a display.
The eleven subcommands fall into four groups.

Which commands need what, plainly. `validate`, `plugins`, `timebase`, `physics`,
`play` and `pack` need neither a display nor a GPU: they read the document, mix
samples, or step a simulation. `render`, `profile` and `frames` need a GPU but no
display server, because they draw into a texture instead of a window. `run` and
`edit` need a display, because a window is what they are.

## Inspect

### `validate <scene>`

Parses the document, runs the envelope rules and each plugin's own checks, and
prints every node beside the plugin that interpreted it, then `N issue(s)`.
Warnings print with a leading `!` and never change the exit code. Exit 1 when
there is any issue.

### `plugins`

Prints `8 plugin(s)`, then one line per kind: the kind, the owning plugin, and
the summary from that plugin's manifest.

### `timebase [--seconds N] [--fps N] [--sample-rate N] [--jitter S] [--verbose]`

Measures video pacing against the audio clock and prints the per-frame report.
`--jitter` makes frames arrive late in a burst so the pacer has something to
correct. Defaults: 30 seconds, 30 fps, 48,000 Hz, no jitter. No window, no sound
card, no GPU.

## Render

### `render <scene> --out <path.png>`

The still lane. The camera draws into a texture and the pixels come back through
the renderer's own screenshot path, so no display server is involved. Flags:
`--frames N` (not before this frame — the capture also waits until nothing is
left to compile), `--views N` (1 to 64, writing `<name>-1.png` and so on),
`--timeout S` (default 60, counted from the request), `--at S` (pin the scene
clock to that second), and `--target <id>` (read the image of that `[[cameras]]`
entry instead of the main camera's). Only `.png` is written; another extension
is refused before anything is created.

### `profile <scene> --out <csv>`

A still lane with a different ending: the same headless application, driven by
this program, measured step by step. `--frames N` (default 300), `--timeout S`
(default 300), `--at S`, `--gpu-sync` (wait for the GPU queue to finish every
measured frame) and `--breakdown` (record each main schedule separately). The
CSV is one line per frame so the summary can be recomputed elsewhere.

### `frames <scene> --out <dir>`

Writes `frame-00001.png` and up, one per frame, with the clock pinned at each
frame's moment, plus `sound.wav` mixed for the same duration. `--seconds`
(default 2), `--fps` (default 12), and `--encode <path>` to have ffmpeg join
them. Headless; the frame cap is 10,000.

## Drive

### `run <scene>`

Shows the scene in a window. With `edit`, one of the two commands that need a
display.
`--screenshot <path>` takes one still once the scene has settled and exits;
`--frames`, `--views`, `--timeout` and `--at` work as they do for `render`.
`--resize WxH` resizes the window after mounting and before the capture, which
exercises the runtime resize path a document that merely declares its size never
does; it requires `--screenshot` and conflicts with `--watch`. `--watch`
re-reads the file every fifty milliseconds and shows the new document, keeping
the old one when the plugins refuse it. `--serve-mcp` serves the tool surface on
standard input and output; `--capture-dir <dir>` writes `frame-<n>.png` pictures
and an `edits.jsonl` beside them while serving or watching.

### `edit <scene>`

Opens the scene with an egui panel beside it. Every change the panel makes is the
same `object.update` call an agent makes, against an expected revision. Also
needs a display. `--screenshot`, `--frames`, `--timeout` and `--at` as above;
`--set node.axis=value` applies an edit before the first frame.

### `play <scene> --audio <path.wav>`

Mixes the scene's sounds into one WAV and advances the clock by the samples that
file actually takes, block by block, exactly as a device callback would. Then
prints the per-frame account of how far each video frame was from the sound.
`--seconds` (30), `--fps` (30), `--sample-rate` (48,000), `--channels` (1 to 8,
default 1), `--frames <csv>` for the per-frame table. No sound card, no window.
Exit 1 when the run does not pass its own in-sync checks.

### `physics <scene> --out <csv>`

Runs the scene's physics for `--steps` steps (default 10,000) and writes one
line per node per step. No renderer, no display: this is the lane the
determinism claim is checked in.

## Compose

### `pack <scene> --out <dir>`

Collects the files the document names into a pack: the bytes, content-addressed
under `files/`, a cooked `scene.toml` in which each file-valued key names the
packed copy, and a `pack.toml` manifest. Which keys are files is the plugins'
answer, not this command's — no kind is named here. `--check` verifies a pack
against the scene instead of writing one, and exits 1 on a mismatch.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | The command did its job. |
| 1 | The scene is wrong: bad TOML, a broken envelope rule, an unowned kind, a pack that does not match. |
| 2 | The tool could not do its job: a bad argument, an unreadable file, a still not saved. |
| 3 | A screenshot was requested and never captured before its timeout. |
| 4 | A scene asset failed to load, so the still would have been the scene without it. |

`render`, `profile`, `physics`, `frames`, `pack` and `run` perform the check
`validate` performs, on the same files, before they do anything: a scene that
fails it exits 1 before a window opens or a picture is drawn. `play` performs it
inside the mix. `edit` opens the document as it stands, which is what makes it
useful for fixing one. Bad arguments are clap's, and clap exits 2.

See also: [scene documents](scene-document.md) · [MCP](mcp.md)
