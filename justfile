set shell := ["bash", "-c"]

import? "./.just/celestia-devtools.just"

_default:
    @just --list

# Type-check all targets.
check:
    cargo check --workspace --all-targets

# Lint with clippy (deny warnings).
lint:
    cargo clippy --workspace --all-targets -- -D warnings
    # The engine-free crates' wasm-only files (`host.rs`, `boot.rs`) are behind
    # `#[cfg(target_family = "wasm")]` and the host line above never sees them;
    # the first cut shipped with seven lint errors there and a green gate.
    cargo clippy --target wasm32-wasip2 -p midori-web --lib -- -D warnings

# Run all tests (headless; none of them opens a window).
test:
    cargo test --workspace

# Format check.
fmt:
    cargo fmt --all -- --check

# Format write.
fmt-write:
    cargo fmt --all

# Dependency licences: permissive only, no AGPL/GPL/LGPL in the tree.
licenses:
    cargo deny check licenses bans sources

# The still and session tools check themselves. No display needed.
tools-selftest:
    python3 tools/check_still.py --selftest
    python3 tools/board.py --selftest
    python3 tools/evidence.py --selftest
    python3 tools/still.py --selftest
    python3 tools/mcp_session.py --selftest
    python3 tools/mcp_shot.py --selftest
    python3 tools/av_sync.py --selftest
    python3 tools/reload.py --selftest
    python3 tools/profile.py --selftest
    python3 tools/cas.py --selftest
    python3 tools/determinism.py --selftest
    python3 tools/chest_scene.py --selftest
    python3 tools/film.py --selftest
    python3 tools/editor.py --selftest
    python3 tools/particles.py --selftest
    python3 tools/compute.py --selftest
    python3 tools/verify.py --selftest
    python3 tools/make_glb.py --selftest
    python3 tools/make_lit_glb.py --selftest
    python3 tools/three_examples.py --selftest
    python3 tools/gate.py --selftest
    python3 tools/capture_resize.py --selftest
    python3 tools/resize_lane.py --selftest
    python3 tools/capture_cubes.py --selftest
    python3 tools/export_cubes_glb.py --selftest
    python3 tools/one_material_glb.py --selftest
    python3 tools/scenes_validate.py --selftest
    python3 tools/lines_probe.py --selftest
    python3 tools/decay_probe.py --selftest
    python3 tools/offscreen_probe.py --selftest
    python3 tools/capability_scan.py --selftest
    python3 tools/skybox_probe.py --selftest
    python3 tools/glb_external_texture.py --selftest
    python3 tools/envmap_probe.py --selftest
    python3 tools/clipping_probe.py --selftest
    python3 tools/parity_report.py --selftest
    python3 tools/parity_corpus.py --selftest
    python3 tools/perf_probe.py --selftest
    python3 tools/wasip2_closure.py --selftest
    python3 tools/lambert_probe.py --selftest
    python3 tools/web_probe.py --selftest

# One-shot gate: the fast half. Everything here is a unit test or a tool's own
# selftest — nothing in it runs the real binary.
gate: fmt lint test licenses tools-selftest

# Everything, including the lanes that run the real binary: `tools/verify.py`
# holds the list, so the same checks run with or without `just` on the path (the
# host this was written on had no `just` at all, which is why it is a script).
verify:
    python3 tools/verify.py

# Render a scene with the real binary (under Xvfb when there is no display) and
# check the still against the `*.still.toml` next to the scene. Host-side: the
# container lane has no display and no Vulkan driver, so it cannot render.
still scene="scenes/shapes.toml":
    python3 tools/still.py {{scene}}

# The same still, drawn into a texture instead of a window: no display server,
# no Xvfb, no Vulkan surface. Measured byte-identical to the windowed lane.
still-headless scene="scenes/shapes.toml":
    python3 tools/still.py {{scene}} --headless

# Drive the real binary over the Model Context Protocol and check the frames it
# recorded: every edit on screen in the frame that mounted it, and nothing else
# in the picture blinking. Host-side, for the same reason `still` is.
session spec="scenes/mcp/stage.session.toml":
    python3 tools/mcp_session.py {{spec}}

# Play a scene's sounds against the clock and check both: the WAV (every source
# in it, at the pitch its file holds) and the frames (each within one frame of
# the sound, and the clock exactly where the samples say).
av spec="scenes/av/timeline.av.toml":
    python3 tools/av_sync.py {{spec}}

# The bus and spatialisation numbers, measured every run: two tones panned to
# opposite sides at half volume, and one behind an 800 Hz filter.
av-buses spec="scenes/av/mixed.av.toml":
    python3 tools/av_sync.py {{spec}}

# chest's display board as a midori scene: the importer that makes M0's last line
# one command once a real export is at hand.
chest-board board="scenes/chest/board.json" out="scenes/chest/board.toml":
    python3 tools/chest_scene.py {{board}} --out {{out}} --title "chest — display board"

# What the web-editor research measured, kept true: the engine and every plugin
# compile for the browser, and the one feature that was needed stays needed.
# (Compiling is not running — the research document lists what panics at run
# time, and none of it is in the engine or the plugins.)
wasm:
    cargo check --offline -p midori-engine -p midori-scene -p midori-plugin -p midori-audio --target wasm32-unknown-unknown
    cargo check --offline -p midori-mcp -p midori-plugin-ui -p midori-plugin-model -p midori-plugin-sound -p midori-plugin-physics -p midori-plugin-anim -p midori-plugin-particles -p midori-plugin-shape --target wasm32-unknown-unknown

# The files a scene names, collected by content, and a check that a pack still
# says what it said: the content pipeline's first half.
pack scene="scenes/bench/two.toml" out_dir="target/pack":
    cargo run --quiet --offline --locked --package midori-cli -- pack {{scene}} --out {{out_dir}}
    cargo run --quiet --offline --locked --package midori-cli -- pack {{scene}} --out {{out_dir}} --check

# A pack run without the directory it was made from: the cooked document names
# the pack's own bytes, and the still it renders is the *same picture* — compared
# by hash, because "the still specs passed" means the colours arrived, not that
# the picture is the one the original scene draws.
pack-run scene="scenes/bench/two.toml" out_dir="target/pack":
    cargo run --quiet --offline --locked --package midori-cli -- pack {{scene}} --out {{out_dir}}
    env -u DISPLAY cargo run --quiet --offline --locked --package midori-cli -- render {{scene}} --out {{out_dir}}/original.png
    env -u DISPLAY cargo run --quiet --offline --locked --package midori-cli -- render {{out_dir}}/scene.toml --out {{out_dir}}/packed.png
    cmp {{out_dir}}/original.png {{out_dir}}/packed.png

# A hundred thousand particles, asked for under a budget they cannot meet: the
# field comes down, and nothing crashes.
particles out_dir="target/particles":
    python3 tools/particles.py

# The desktop editor, driven: two runs of the real binary, and the pictures
# checked for a panel that behaves.
editor scene="scenes/bench/two.toml" out_dir="target/editor":
    python3 tools/editor.py {{scene}} --out {{out_dir}}

# A film: the frames and the sound through ffmpeg, then read back with ffprobe
# and compared frame by frame. The checking tool is not ours, which is the point.
film scene="scenes/anim/sway.toml" out_dir="target/film":
    python3 tools/film.py {{scene}} --out {{out_dir}}

# One PNG per frame of a timeline, plus the sound for the same seconds: the
# film stock M0's by-products are made of, with no display server.
frames scene="scenes/anim/sway.toml" seconds="2.0" fps="8" out_dir="target/frames":
    cargo run --quiet --offline --locked --package midori-cli -- frames {{scene}} --out {{out_dir}} --seconds {{seconds}} --fps {{fps}}

# The same physics scene twice, byte for byte, with a negative control: the
# determinism claim M2 makes, as a check that keeps being run.
determinism scene="scenes/physics/fall.toml" steps="10000":
    python3 tools/determinism.py {{scene}} --steps {{steps}}

# 32 clients writing to one scene at once, and the count of lost updates: the
# revision has to advance exactly as often as there were accepted writes.
cas scene="scenes/mcp/stage.toml" clients="32" rounds="8":
    python3 tools/cas.py {{scene}} --clients {{clients}} --rounds {{rounds}}

# Measure a scene's frame time: the whole run and the part after the shader
# compiler, recomputed by a second implementation from the CSV, with the tail
# drawn.
profile scene="scenes/bench/two.toml":
    python3 tools/profile.py {{scene}}

# Edit the scene file while the real binary shows it, and time the change:
# within half a second, with the picture agreeing, and a document the plugins
# refuse changing nothing.
reload scene="scenes/bench/two.toml":
    python3 tools/reload.py {{scene}}
