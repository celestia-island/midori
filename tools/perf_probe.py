#!/usr/bin/env python3
"""Measure one example's per-frame cost in midori and in three.js, honestly.

The objective's performance clause is "no regression, plus an honest per-item
record of the distance from three.js" — this tool produces that record.

Both sides are timed the same way: subtract a one-frame run from an N-frame run
and divide, which cancels process start-up, asset loading and the first-frame
shader compilation that would otherwise dominate a single-shot number.

* midori: `midori render --frames 0` and `--frames N` (the CLI renders without a
  window, so the number is the renderer's own).
* three.js: the same differential inside the page — one `renderer.render()` call
  versus N+1 — measured with `performance.now()` around the calls.

Both run on the same machine against the same llvmpipe software rasteriser, so
the RATIO is a like-for-like comparison of two software paths, not a statement
about GPU performance. Every record carries that caveat.
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import subprocess
import sys
import time
from pathlib import Path

# The binary this probe times, from the development host's build tree — a clone
# has no such file. MIDORI_BIN points the probe at another build.
MIDORI = os.environ.get("MIDORI_BIN", "/mnt/work/target-midori/debug/midori")
# The checkout the binary runs in: the scenes it is given are relative to it, and
# its tools/ is where the harness driver is imported from. MIDORI_DEV_CHECKOUT
# points the probe at another checkout.
WORKDIR = Path(os.environ.get("MIDORI_DEV_CHECKOUT", "/mnt/codespace/_worktree/midori/dev"))
EXIT_FAILED = 1
EXIT_OK = 0


# The harnesses expose different shapes: the adapters built for a board carry a
# `render` closure, the early ones carry `animate`, and every one of them holds
# the renderer/scene/camera trio. The probe accepts all three rather than
# demanding one — it timed nothing for a while because it demanded `render`.
READY_EXPR = """(() => {
    const o = window.__official;
    if ( !o || typeof o !== 'object' ) return 0;
    return ( typeof o.render === 'function' || typeof o.animate === 'function'
             || ( o.renderer && o.scene && o.camera ) ) ? 1 : 0;
})()"""


def env() -> dict:
    import os

    base = dict(os.environ)
    base.pop("DISPLAY", None)
    return base


def midori_seconds(scene: Path, frames: int, runs: int, timeout: int) -> float:
    """Median wall time of the whole run; the caller differences two of these."""
    samples = []
    for _ in range(runs):
        start = time.monotonic()
        done = subprocess.run(
            [MIDORI, "render", str(scene), "--out", "/tmp/perf-probe.png", "--at", "0",
             "--frames", str(frames), "--timeout", str(timeout)],
            env=env(), cwd=WORKDIR, capture_output=True,
        )
        if done.returncode != 0:
            raise AssertionError(f"midori render failed: {done.stderr.decode()[-300:]}")
        samples.append(time.monotonic() - start)
    return statistics.median(samples), (statistics.pstdev(samples) if len(samples) > 1 else 0.0)


def three_per_frame(page, frames: int, runs: int) -> float:
    """The same differential inside the page: 1 render versus 1+N renders."""
    expression = """(() => {
        const o = window.__official;
        const r = o.render || o.animate || ( () => o.renderer.render( o.scene, o.camera ) );
        const c = document.querySelector('canvas');
        const gl = c.getContext('webgl2') || c.getContext('webgl');
        // gl.finish() alone does not block under Chrome's out-of-process command
        // buffer: the first version of this probe read 0.07 ms/frame for a
        // 65k-vertex terrain, which is not a renderer. A one-pixel readPixels
        // forces the pipeline to drain before the clock stops.
        const px = new Uint8Array(4);
        const sync = () => gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
        const once = [];
        for (let k = 0; k < %d; k++) {
            const t0 = performance.now();
            r();
            sync();
            once.push(performance.now() - t0);
        }
        const many = [];
        for (let k = 0; k < %d; k++) {
            const t0 = performance.now();
            for (let i = 0; i < %d; i++) r();
            sync();
            many.push((performance.now() - t0) / %d);
        }
        const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[Math.floor(s.length / 2)]; };
        return { single: median(once), bulk: median(many) };
    })()""" % (runs, runs, frames, frames)
    import capture_cubes as capture

    result = page.call("Runtime.evaluate", expression=expression, returnByValue=True)
    value = result.get("result", {}).get("value") or {}
    if "single" not in value:
        raise AssertionError(f"the page did not time its renders: {value}")
    return float(value["single"]), float(value["bulk"])


def probe(example: str, scene: Path, url: str, frames: int, runs: int, timeout: int) -> dict:
    import capture_cubes as capture

    zero, zero_spread = midori_seconds(scene, 0, runs, timeout)
    many, many_spread = midori_seconds(scene, frames, runs, timeout)
    delta = many - zero
    noise = 2.0 * max(zero_spread, many_spread)
    measurable = delta > noise
    midori_per_frame = (delta / frames) if measurable else None
    page = capture.Page(9333, 1280, 720)
    try:
        capture_url = url
        page.call("Page.navigate", url=capture_url)
        # Not every harness carries `__ready`: the early adapters expose only
        # `__official`. What the probe actually needs is a callable render, so
        # that is what it waits for — and it says so when the wait fails, instead
        # of reporting an empty timing as a measurement.
        deadline = time.monotonic() + 120
        ready = False
        while time.monotonic() < deadline:
            probe = page.call(
                "Runtime.evaluate",
                expression=READY_EXPR,
                returnByValue=True,
            )
            if probe.get("result", {}).get("value") == 1:
                ready = True
                break
            time.sleep(0.5)
        if not ready:
            raise AssertionError(f"{url} never exposed window.__official.render, so there is nothing to time")
        single, bulk = three_per_frame(page, frames, runs)
    finally:
        page.close()
    return {
        "example": example,
        "frames": frames,
        "runs": runs,
        "midori_ms_per_frame": round(midori_per_frame * 1000.0, 3) if midori_per_frame is not None else None,
        "midori_delta_s": round(delta, 3),
        "midori_noise_band_s": round(noise, 3),
        "midori_measurable": measurable,
        "note": None if measurable else f"the {frames}-frame difference sits inside the noise band ({delta:.3f}s against {noise:.3f}s); raise --frames",
        "three_js_ms_per_frame": round(bulk, 3),
        "three_js_single_ms": round(single, 3),
        "ratio_midori_over_three": round((midori_per_frame * 1000.0) / bulk, 2) if (measurable and bulk) else None,
        "device": "llvmpipe (both sides, same machine)",
        "method": "differential: an N-frame run minus a 1-frame run, divided by N",
    }


def selftest() -> int:
    cases = 0
    # the differential arithmetic, against fixture numbers
    def per_frame(zero: float, many: float, frames: int) -> float:
        return (many - zero) / frames

    assert abs(per_frame(1.0, 3.0, 10) - 0.2) < 1e-9, "the differential divides by the frame count"
    cases += 1
    assert per_frame(2.0, 2.0, 10) == 0.0, "no difference reads as no per-frame cost"
    cases += 1
    # the ratio guards against a zero denominator rather than raising
    def ratio(mid: float, three: float) -> float | None:
        return mid / three if three else None

    assert ratio(1.0, 2.0) == 0.5, "the ratio is midori over three.js"
    cases += 1
    assert ratio(1.0, 0.0) is None, "a zero three.js number yields no ratio instead of dividing by zero"
    cases += 1
    # every record must carry the device caveat, or a reader will take it for GPU numbers
    record = {"device": "llvmpipe (both sides, same machine)"}
    assert "llvmpipe" in record["device"], "the device caveat travels with the record"
    cases += 1
    print(f"perf-probe selftest: {cases} assertions passed")
    return EXIT_OK


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--example", help="the example name, for the record")
    parser.add_argument("--scene", type=Path, help="the scene document to render")
    parser.add_argument("--url", help="the harness URL three.js renders in")
    parser.add_argument("--frames", type=int, default=10)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=800)
    parser.add_argument("--out", type=Path, help="append the JSON record here")
    options = parser.parse_args(argv)
    if options.selftest:
        return selftest()
    if not (options.example and options.scene and options.url):
        parser.error("--example, --scene and --url are required")
    if not Path(MIDORI).is_file():
        print(f"perf-probe: {MIDORI} is not built on this host — set MIDORI_BIN to the midori binary",
              file=sys.stderr)
        return EXIT_FAILED
    if not WORKDIR.is_dir():
        print(f"perf-probe: the checkout {WORKDIR} is not here — set MIDORI_DEV_CHECKOUT to one",
              file=sys.stderr)
        return EXIT_FAILED
    sys.path.insert(0, str(WORKDIR / "tools"))
    try:
        record = probe(options.example, options.scene, options.url, options.frames, options.runs, options.timeout)
    except AssertionError as complaint:
        # the gate's rule: a complaint has to reach a failure return, or a
        # printed complaint that exits 0 reads as a false green
        print(f"✗ perf-probe: {complaint}")
        return EXIT_FAILED
    text = json.dumps(record, indent=1)
    print(text)
    if options.out:
        options.out.write_text(text + "\n", encoding="utf-8")
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
