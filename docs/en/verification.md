# Verification

The repository verifies itself in two halves. The gate is the fast one:
formatting, clippy, unit tests, the licence check, and the self-test of every
tool under `tools/`. Nothing in it runs the binary. The verification run is the
slow one: `tools/verify.py` holds 166 lanes (four of them in a browser) that run the real binary, and prints
what each said and how long it took.

The split exists because the two halves can see different things.

## What a unit test can see, and what only a pixel can

The unit tests here run without a renderer: a bare Bevy `World`, or an app stepped
by hand. That is enough for the dispatcher, the envelope rules and a plugin's
`mount`, and it cannot see the following, all of which happened:

- a deadlock on the first frame, because a system held a standard-stream lock
  while Bevy's logger tried to write from another thread;
- a UI node that mounted correctly and was never laid out, because its root had
  a parent Bevy does not treat as a UI root;
- a screenshot taken before the render pipeline finished compiling, which is a
  picture of part of the scene.

None of those is an assertion about a data structure; each is an assertion about
pixels, so each needs a lane that renders and looks. The complement holds too: a
pixel cannot tell you whether an asset handle was dropped, and a unit test can.
The lanes' job is the part a unit test cannot reach.

## Stills

A **still** is one frame of the real binary, checked against a spec beside the
scene: `scenes/hello.toml` is checked against `scenes/hello.still.toml`.
`tools/still.py` renders it (under `xvfb-run` when there is no display) and
`tools/check_still.py` reads the PNG. A spec says:

```toml
size = [640, 400]

[[samples]]
name = "background"
at = [4, 4]
color = "#0b1020"

[[counts]]
name = "the model the scene puts on the left"
color = "#58a6ff"
at_least = 3000
```

`size` is optional and asserts the image's exact dimensions. A `[[samples]]`
entry asserts one pixel is (close to) one colour; a `[[counts]]` entry asserts a
colour covers at least `at_least` pixels, optionally at most `at_most`. Colours
compare per channel with a tolerance of 6 of 255, because rasterisation and text
anti-aliasing move a channel by a unit or two. A spec that states no expectation
is refused rather than passed: a check that cannot fail guards nothing.

The still is not taken at a fixed frame. Nothing that needs a pipeline is drawn
until the pipeline is compiled, and a software rasteriser takes its time over
that: a capture forced to a frame number was measured incomplete at every frame
from 6 to 15 on some runs. So the binary waits until the renderer has nothing
left to compile, and `--frames` only says "not before this frame".

## Boards

A **board** puts the scene at named moments and holds it against reference
frames — `tools/board.py`, spec `*.board.toml`. It is the format for scenes that
move, and for comparison with another renderer.

```toml
moments = [0.0, 1.0]

[[moves]]
name = "the holographic station"
from = 0.0
to = 1.0
within = [290, 451, 512, 634]
at_least = 20000

[[agreement]]
name = "the hologram, as the browser draws it"
reference = "reference/t0.png"
at = 0.0
within = [290, 451, 512, 634]
max_mean_difference = 7.6
min_correlation = 0.93
```

`moments` is required and non-empty. `[[moves]]` asserts that at least N pixels
change between two of those moments inside a rectangle and nothing outside it;
`[[silhouette]]` compares the lit outline with a reference PNG by intersection
over union; `[[patches]]` compares a rectangle's mean colour with a reference;
and `[[agreement]]` is the strictest — every pixel inside a window against the
reference's, as a mean absolute difference and the weakest of the three channel
correlations. A pixel is *lit* when it differs from black by more than `lit`
(default 8). The reference is compared as it stands; nothing is scaled or
shifted to make it fit. `chrome` rectangles mark parts of a reference that are
page furniture rather than the scene, and are excluded. A spec that states no
expectation is refused.

## A check must be able to fail

Every command-line tool under `tools/` has a `--selftest`, and the gate runs all
of them. A self-test checks the tool's own judgement on inputs whose answer
is known: a still spec with a wrong size must fail, a tolerance of 3000 must be
refused as unusable, a board with no sections must be refused. Without that, a
tool that silently passed everything would look exactly like a green gate.

The lanes hold the same rule in a different form: the check has to be shown to
bite. `tools/determinism.py` runs a scene twice and compares the traces byte for
byte, and then runs a *changed* scene and requires the comparison to differ —
otherwise the first comparison was comparing nothing to nothing.
`scenes/bench/two.toml` exists for the same reason: two models in two colours at
two positions. A plugin that drops the translation the scene gave it overlaps
them and one of the still's two counts goes to zero; a single-model scene cannot
see that defect at all.

The same reasoning produced `tools/scenes_validate.py`, which runs `midori
validate` over every `{scenes,packages/midori-web/scenes}/**/*.toml` that is a scene document, because a scene
nothing reads can rot in place. It skips `*.still.toml`, `*.board.toml`,
`*.av.toml`, `*.session.toml` and `*.film.toml` by name: those are documents
*beside* a scene.

## The parity corpus

The comparisons against three.js and the customer's display board are the
repository's most specific evidence, and the corpus they need is not in the
published tree, because part of it is production data from a customer's
database and the rest is hundreds of megabytes of binary payload.

`tools/parity_corpus.py` is the way back. `--status` reports each moved
directory as present, partial or absent, with what is missing; `--restore`
copies the archived files back after verifying every hash against the archive's
manifest, and refuses the whole restore if the tree already holds a file with
other bytes; `--archive <dir>` names the archive. `tools/verify.py` keeps every
lane that needs the corpus and prints a lane whose scene document is gone as
SKIPPED, naming the missing path and this command — a lane that quietly
disappeared would guard nothing while the summary still read "all lanes passed".

See also: [the command line](cli.md) · [architecture](architecture.md)
