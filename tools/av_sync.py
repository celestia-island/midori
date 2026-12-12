#!/usr/bin/env python3
"""av-sync — check what `midori play` produced: the sound, and the frames against it.

`midori play` mixes a scene's sounds, writes them to a WAV, and paces video
frames against a clock that the samples themselves advance. This tool checks
two things no unit test can: that the WAV really is the sound the scene says
(every source in it, from where it says, and at the pitch its file holds), and
that every frame the run reported was within one frame of the sound with no
drift at all.

    python3 tools/av_sync.py scenes/av/timeline.av.toml
    python3 tools/av_sync.py --selftest

A check spec is a TOML file beside its scene:

    scene = "timeline.toml"
    seconds = 30
    fps = 30
    sample_rate = 48000
    # Analysis windows: [from, to] in seconds, and what must be true in each.
    [[window]]
    name = "only the first tone"
    from = 0.2
    to = 1.2
    hz = 440            # the zero-crossing rate, ± tolerance
    hz_tolerance = 20
    rms = 0.566         # root mean square, ± tolerance
    rms_tolerance = 0.05
    [[window]]
    name = "both tones"
    from = 1.7
    to = 2.7
    hz = 440
    hz_tolerance = 400  # two tones at once: only "there is more here"
    rms = 0.707
    rms_tolerance = 0.06
    louder_than = "only the first tone"

It runs `midori play` itself (the real binary, no shell), then:

- the WAV is exactly `seconds * sample_rate` frames long — a sample lost is a
  clock that has moved, and a ten-minute run has no slack for it;
- each `[[window]]` holds its zero-crossing rate and its RMS;
- a window saying `louder_than` is louder than that one (two sounds summed are
  louder than one, which is how "both are in the mix" is measured);
- every frame of the per-frame report was `Present`ed, its offset is within one
  frame, and the clock ended exactly where the samples say (drift = 0).

Exit codes: 0 everything holds / 1 something did not / 2 the spec could not be
used / 3 a prerequisite is missing or `midori play` did not run. No shell is
used anywhere.
"""

from __future__ import annotations

import argparse
import math
import os
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3


class Unusable(Exception):
    """The spec cannot be used. The message says why."""


class Prerequisite(Exception):
    """Something the run needs is missing. The message says what."""


# ---- reading what was produced -------------------------------------------


def read_wav(path: Path) -> tuple[int, int, list[float]]:
    """A 16-bit WAV as (channels, sample_rate, samples), by walking its chunks.

    Walked rather than assumed: a WAV is a container, and the first version of
    this tool read the data at a fixed offset, which is only true for the WAVs
    ffmpeg happens not to write.
    """
    try:
        bytes_ = path.read_bytes()
    except OSError as error:
        raise Unusable(f"cannot read {path}: {error}") from error
    if len(bytes_) < 12 or bytes_[:4] != b"RIFF" or bytes_[8:12] != b"WAVE":
        raise Unusable(f"{path} is not a WAV file")
    at = 12
    channels = sample_rate = None
    data = None
    while at + 8 <= len(bytes_):
        chunk = bytes_[at : at + 4]
        size = struct.unpack("<I", bytes_[at + 4 : at + 8])[0]
        body = at + 8
        if chunk == b"fmt ":
            if size < 16 or body + 16 > len(bytes_):
                raise Unusable(f"{path}: a `fmt ` chunk too short to read")
            _, channels, sample_rate, _, _, bits = struct.unpack("<HHIIHH", bytes_[body : body + 16])
            if bits != 16:
                raise Unusable(f"{path}: {bits}-bit samples, this tool reads 16")
        elif chunk == b"data":
            if body + size > len(bytes_):
                raise Unusable(f"{path}: the data chunk is cut short")
            data = bytes_[body : body + size]
        at = body + size + (size % 2)
    if channels is None or sample_rate is None or data is None:
        raise Unusable(f"{path} has no `fmt ` or no `data` chunk")
    samples = struct.unpack(f"<{len(data) // 2}h", data)
    return channels, sample_rate, [value / 32768.0 for value in samples]


def mono(samples: list[float], channels: int) -> list[float]:
    if channels <= 1:
        return samples
    return [samples[at] for at in range(0, len(samples) - channels + 1, channels)]


def side(samples: list[float], channels: int, which: str) -> list[float]:
    """One channel of an interleaved stream.

    A window that says `channel = "left"` is asking about the left side alone —
    which is the only way to check a pan, because the sum of two panned opposite
    tones is a sum that says nothing about either.
    """
    if which == "mono":
        return mono(samples, channels)
    if channels < 2:
        return samples
    at = 0 if which == "left" else 1
    return [samples[index] for index in range(at, len(samples) - channels + 1, channels)]


def window_of(samples: list[float], rate: int, start: float, end: float) -> list[float]:
    first = max(0, int(start * rate))
    last = min(len(samples), int(end * rate))
    if last <= first:
        return []
    return samples[first:last]


def zero_crossings(samples: list[float]) -> int:
    return sum(1 for a, b in zip(samples, samples[1:]) if a <= 0.0 < b)


def rms(samples: list[float]) -> float:
    if not samples:
        return 0.0
    return math.sqrt(sum(sample * sample for sample in samples) / len(samples))


def measured(samples: list[float], rate: int) -> dict:
    seconds = len(samples) / rate if rate else 0.0
    return {
        "hz": zero_crossings(samples) / seconds if seconds else 0.0,
        "rms": rms(samples),
        "samples": len(samples),
    }


# ---- the spec -------------------------------------------------------------


def load_spec(path: Path) -> dict:
    try:
        spec = tomllib.loads(path.read_text(encoding="utf-8"))
    except OSError as error:
        raise Unusable(f"cannot read {path}: {error}") from error
    except tomllib.TOMLDecodeError as error:
        raise Unusable(f"{path} is not valid TOML: {error}") from error
    for key in spec:
        if key not in {"scene", "seconds", "fps", "sample_rate", "channels", "window", "allow_clipping"}:
            raise Unusable(f"{path}: `{key}` is not something an a/v spec can say")
    scene = spec.get("scene")
    if not isinstance(scene, str) or not scene:
        raise Unusable(f"{path}: `scene` names the scene to play")
    if not (path.parent / scene).is_file():
        raise Unusable(f"{path}: no scene at {scene}")
    for key, default, low in (("seconds", 30.0, 0.0), ("fps", 30.0, 0.0), ("sample_rate", 48_000, 0)):
        value = spec.get(key, default)
        if not isinstance(value, (int, float)) or value <= low:
            raise Unusable(f"{path}: `{key}` must be a positive number")
        spec[key] = value
    spec["sample_rate"] = int(spec["sample_rate"])
    spec["channels"] = int(spec.get("channels", 1))
    if not 1 <= spec["channels"] <= 8:
        raise Unusable(f"{path}: `channels` must be 1 to 8")
    windows = spec.get("window", [])
    if not windows:
        raise Unusable(f"{path}: no `[[window]]`, so nothing about the sound is checked")
    names = set()
    for index, window in enumerate(windows):
        where = f"`[[window]]` #{index + 1}"
        if not isinstance(window, dict):
            raise Unusable(f"{where} must be a table")
        if "channel" in window and window["channel"] not in {"mono", "left", "right"}:
            raise Unusable(f"{where}: `channel` is `{window['channel']}`, not mono, left or right")
        for key in window:
            if key not in {
                "name",
                "from",
                "to",
                "hz",
                "hz_tolerance",
                "rms",
                "rms_tolerance",
                "louder_than",
                "channel",
            }:
                raise Unusable(f"{where}: `{key}` is not something a window can say")
        if not window.get("name"):
            raise Unusable(f"{where}: `name` says what the window is")
        if window["name"] in names:
            raise Unusable(f"{where}: `{window['name']}` names two windows")
        names.add(window["name"])
        first, last = window.get("from"), window.get("to")
        if not isinstance(first, (int, float)) or not isinstance(last, (int, float)) or last <= first:
            raise Unusable(f"{where} ({window['name']}): `from` and `to` must be seconds, `to` after `from`")
        if last > spec["seconds"] + 1e-9:
            raise Unusable(f"{where} ({window['name']}): the window ends at {last} s, past the {spec['seconds']} s timeline")
        if "hz" in window and not isinstance(window["hz"], (int, float)):
            raise Unusable(f"{where} ({window['name']}): `hz` must be a number")
        if "rms" in window and not isinstance(window["rms"], (int, float)):
            raise Unusable(f"{where} ({window['name']}): `rms` must be a number")
    for window in windows:
        against = window.get("louder_than")
        if against is not None and against not in names:
            raise Unusable(f"`{window['name']}` says `louder_than = {against!r}`, which is not a window")
    return spec


# ---- running the binary ---------------------------------------------------


def play_command(scene: Path, audio: Path, frames: Path, spec: dict) -> list[str]:
    return [
        "cargo",
        "run",
        "--quiet",
        "--offline",
        "--locked",
        "--package",
        "midori-cli",
        "--",
        "play",
        str(scene),
        "--seconds",
        f"{spec['seconds']:g}",
        "--fps",
        f"{spec['fps']:g}",
        "--sample-rate",
        str(spec["sample_rate"]),
        "--channels",
        str(spec["channels"]),
        "--audio",
        str(audio),
        "--frames",
        str(frames),
    ]


def parse_frame_report(path: Path) -> list[dict]:
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise Unusable(f"cannot read the frame report {path}: {error}") from error
    if not lines or not lines[0].startswith("frame,"):
        raise Unusable(f"{path} does not start with a header")
    rows = []
    for line in lines[1:]:
        if not line.strip():
            continue
        frame, decision, due, presented, offset = line.split(",")
        rows.append(
            {
                "frame": int(frame),
                "decision": decision,
                "due_at": float(due),
                "presented_at": float(presented),
                "offset_ms": float(offset),
            }
        )
    return rows


def drift_line(spec: dict) -> int | None:
    """The drift the binary reported, or `None` when it did not report one."""
    line = spec.get("_stdout", "")
    for text in line.splitlines():
        if "clock" in text and "drift" in text:
            after = text.split("drift", 1)[1].strip()
            number = after.split()[0] if after.split() else ""
            try:
                return int(number)
            except ValueError:
                return None
    return None


def check(
    spec: dict,
    samples: list[float],
    rate: int,
    rows: list[dict],
    interleaved: list[float] | None = None,
    channels: int = 1,
) -> list[tuple[str, bool, str]]:
    """Every check, as (name, holds, what was measured).

    `samples` is the mix as one signal (the mono sum of a stereo file, or the
    file itself); `interleaved` is the file as written, so that a window which
    names a `channel` can look at one side of a pan. A window that names no
    channel looks at the mix, as every window did before.
    """
    results: list[tuple[str, bool, str]] = []
    wanted = round(spec["seconds"] * spec["sample_rate"])
    results.append(
        (
            "the sound is exactly as long as the timeline",
            len(samples) == wanted,
            f"{len(samples)} frames, expected {wanted}",
        )
    )
    # A mix that overdrives is a mix that clips: the samples at full scale are
    # the peaks that were cut off, and they are a fact about the run rather
    # than a matter of taste. A scene that means to overdrive says so.
    # A clipped sample does not read as 1.0: the sink writes `round(v*32768)`
    # clamped to `i16::MAX`, and this reader divides by 32768, so a clipped
    # +full-scale sample reads back as 32767/32768. A threshold of ">= 1.0"
    # therefore catches clipping in one direction and misses it in the other.
    clipped = sum(1 for sample in samples if abs(sample) >= 32766.0 / 32768.0)
    if not spec.get("allow_clipping", False):
        results.append(
            (
                "the mix does not clip",
                clipped == 0,
                f"{clipped} sample(s) at full scale",
            )
        )
    measured_windows: dict[str, dict] = {}
    for window in spec["window"]:
        source = samples
        which = window.get("channel")
        if which:
            if interleaved is None:
                results.append((window["name"], False, "`channel` needs the interleaved samples"))
                continue
            source = side(interleaved, channels, which)
        inside = window_of(source, rate, window["from"], window["to"])
        found = measured(inside, rate)
        measured_windows[window["name"]] = found
        if not inside:
            results.append((window["name"], False, "the window is empty"))
            continue
        if "hz" in window:
            tolerance = window.get("hz_tolerance", 20)
            results.append(
                (
                    f"{window['name']}: pitch",
                    abs(found["hz"] - window["hz"]) <= tolerance,
                    f"{found['hz']:.0f} Hz, expected {window['hz']:g} ± {tolerance:g}",
                )
            )
        if "rms" in window:
            tolerance = window.get("rms_tolerance", 0.05)
            results.append(
                (
                    f"{window['name']}: loudness",
                    abs(found["rms"] - window["rms"]) <= tolerance,
                    f"rms {found['rms']:.3f}, expected {window['rms']:.3f} ± {tolerance:.3f}",
                )
            )
    for window in spec["window"]:
        against = window.get("louder_than")
        if against is None:
            continue
        ours = measured_windows[window["name"]]["rms"]
        theirs = measured_windows[against]["rms"]
        results.append(
            (
                f"{window['name']}: louder than `{against}`",
                ours > theirs,
                f"rms {ours:.3f} vs {theirs:.3f}",
            )
        )
    # The frames.
    if not rows:
        results.append(("the run reported frames", False, "no frame rows"))
        return results
    # `FrameDecision::Render` is what the pacer says for a frame that is shown;
    # `Drop` and `Hold` are the two ways it can say "not this one".
    dropped = [row for row in rows if row["decision"] != "Render"]
    results.append(
        (
            "every frame was shown",
            not dropped,
            f"{len(dropped)} of {len(rows)} were held or dropped",
        )
    )
    worst = max((abs(row["offset_ms"]) for row in rows), default=0.0)
    period_ms = 1000.0 / spec["fps"]
    results.append(
        (
            "every frame within one frame of the sound",
            worst <= period_ms,
            f"largest offset {worst:.3f} ms, one frame is {period_ms:.1f} ms",
        )
    )
    # `pace` stops at the first frame due at or past the end of the audio, so a
    # timeline of `seconds` holds `ceil(seconds * fps)` frames: 30 s at 30 fps
    # is 900, and 30 s at 29.97 is 900 too (899 * 1/29.97 = 29.997).
    wanted_rows = math.ceil(spec["seconds"] * spec["fps"] - 1e-9)
    results.append(
        (
            "a frame for every frame period",
            len(rows) == wanted_rows,
            f"{len(rows)} rows, expected {wanted_rows}",
        )
    )
    # The report's columns are each other's: `frame` counts the frames, and
    # `presented_at` is where the clock was, which is what `offset_ms` is the
    # difference of. Without this a report of zeroes passes every check above.
    indices = [row["frame"] for row in rows]
    results.append(
        (
            "the report names its frames in order",
            indices == list(range(len(rows))),
            f"frames {indices[:3]}…{indices[-1:]} for {len(rows)} rows",
        )
    )
    inconsisted = [
        row
        for row in rows
        if abs(row["presented_at"] - row["due_at"] - row["offset_ms"] / 1000.0) > 1e-5
    ]
    results.append(
        (
            "each row's clock, due time and offset agree",
            not inconsisted,
            f"{len(inconsisted)} row(s) disagree, first {inconsisted[0] if inconsisted else '-'}",
        )
    )
    # The binary's own drift line, from its own account of the clock against
    # the timeline. It cannot be derived from the CSV (which has no clock
    # column that is independent of the offsets), so it is read where it is
    # written — and a run that did not write one is a run that says nothing.
    drift = drift_line(spec)
    results.append(
        (
            "the clock ended at the timeline's length",
            drift is not None and drift == 0,
            "no drift line was written" if drift is None else f"drift {drift} frame(s)",
        )
    )
    # Drift, as the clock's own account and as the rows' last due time.
    last_due = max(row["due_at"] for row in rows)
    results.append(
        (
            "the last frame was due where the timeline ends",
            abs(last_due - (wanted_rows - 1) / spec["fps"]) < 1e-5,
            f"due at {last_due:.6f} s",
        )
    )
    return results


def run(spec_path: Path, out: Path, timeout: int) -> int:
    spec = load_spec(spec_path)
    scene = (spec_path.parent / spec["scene"]).resolve()
    audio = out / "mix.wav"
    frames = out / "frames.csv"
    command = play_command(scene, audio, frames, spec)
    print(f"av-sync: {shlex.join(command)}", file=sys.stderr)
    environment = dict(os.environ)
    if shutil.which("cargo") is None:
        raise Prerequisite("no `cargo` on PATH: this lane runs the real binary")
    try:
        run_ = subprocess.run(
            command,
            cwd=ROOT,
            env=environment,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        print(f"av-sync: `midori play` did not finish within {timeout} s", file=sys.stderr)
        return EXIT_PREREQUISITE
    except OSError as error:
        print(f"av-sync: the binary could not be run: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE
    (out / "play.stdout").write_text(run_.stdout, encoding="utf-8")
    (out / "play.stderr").write_text(run_.stderr, encoding="utf-8")
    if run_.returncode != 0:
        print(f"av-sync: `midori play` exited with {run_.returncode}", file=sys.stderr)
        print(run_.stderr[-2000:], file=sys.stderr)
        return EXIT_FAILED
    try:
        channels, rate, samples = read_wav(audio)
        rows = parse_frame_report(frames)
    except Unusable as error:
        # What the run produced is not something this tool can read: a broken
        # run, not a broken spec. (The spec was read before the binary ran.)
        print(f"av-sync: the run did not leave a usable WAV and report: {error}", file=sys.stderr)
        return EXIT_FAILED
    if rate != spec["sample_rate"] or channels != spec["channels"]:
        print(
            f"av-sync: the file is {rate} Hz {channels} channel(s), the spec asks for "
            f"{spec['sample_rate']} Hz {spec['channels']}",
            file=sys.stderr,
        )
        return EXIT_FAILED
    spec["_stdout"] = (out / "play.stdout").read_text(encoding="utf-8", errors="replace")
    results = check(spec, mono(samples, channels), rate, rows, samples, channels)
    for name, holds, detail in results:
        print(f"{'✓' if holds else '✗'} {name}: {detail}", file=sys.stderr)
    failed = [name for name, holds, _ in results if not holds]
    # `samples` is the whole file, interleaved: a stereo file of two seconds has
    # twice as many values as it has frames, and dividing by the rate alone
    # reported it as four seconds. (Measured on the bus scene, which is stereo.)
    print(
        f"av-sync: {len(results) - len(failed)} of {len(results)} checks hold; "
        f"{len(samples) / (rate * max(channels, 1)):.3f} s of sound, {len(rows)} frames",
        file=sys.stderr,
    )
    if failed:
        return EXIT_FAILED
    return 0


# ---- the tool's own checks ------------------------------------------------


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    def refuses(action, what: str) -> None:
        nonlocal checks
        checks += 1
        try:
            action()
        except Unusable as error:
            assert what in str(error), f"expected {what!r} in {error}"
            return
        raise AssertionError(f"expected {what!r} to be refused")

    def write_wav(path: Path, rate: int, channels: int, tones: list[tuple[float, float, float]]) -> None:
        """`tones` are (hz, amplitude, seconds) summed into one mono stream."""
        frames = int(rate * sum(seconds for _, _, seconds in tones))
        data = bytearray()
        for index in range(frames):
            at = index / rate
            value = sum(a * math.sin(2 * math.pi * hz * at) for hz, a, _ in tones)
            data += struct.pack("<h", int(max(-1.0, min(1.0, value)) * 32767))
        header = b"RIFF" + struct.pack("<I", 36 + len(data)) + b"WAVE"
        header += b"fmt " + struct.pack("<IHHIIHH", 16, 1, channels, rate, rate * channels * 2, channels * 2, 16)
        header += b"data" + struct.pack("<I", len(data))
        path.write_bytes(header + bytes(data))

    with tempfile.TemporaryDirectory(prefix="av-sync-selftest-") as scratch:
        root = Path(scratch)
        # Reading a WAV, and the measurements over it.
        path = root / "tone.wav"
        write_wav(path, 48_000, 1, [(440.0, 0.8, 1.0)])
        channels, rate, samples = read_wav(path)
        expect((channels, rate) == (1, 48_000), "the header is read")
        expect(len(samples) == 48_000, f"one second: {len(samples)}")
        expect(abs(measured(samples, rate)["hz"] - 440) <= 2, f"440 Hz: {measured(samples, rate)}")
        expect(abs(rms(samples) - 0.8 / math.sqrt(2)) < 0.01, f"rms of a 0.8 tone: {rms(samples)}")
        expect(zero_crossings([-1, 1, -1, 1]) == 2 and zero_crossings([0.0, 0.0]) == 0, "crossings")
        # Two tones are louder than one, which is how "both are in it" is read.
        both = root / "both.wav"
        write_wav(both, 48_000, 1, [(440.0, 0.8, 0.5), (1320.0, 0.6, 0.5)])
        _, _, two = read_wav(both)
        expect(rms(two) > rms(samples), f"two tones louder: {rms(two)} vs {rms(samples)}")
        # A window that is not there.
        expect(window_of(samples, rate, 5.0, 6.0) == [], "an empty window")
        # A stereo file is folded down for measurement.
        stereo = root / "stereo.wav"
        write_wav(stereo, 8_000, 1, [(100.0, 0.5, 0.1)])
        _, _, mono_one = read_wav(stereo)
        expect(len(mono(mono_one, 1)) == len(mono_one), "mono is itself")
        # A file that is not a WAV, and one cut short.
        (root / "notes.txt").write_bytes(b"hello")
        refuses(lambda: read_wav(root / "notes.txt"), "not a WAV")
        # A file cut inside its samples: the header is there, the data is not.
        cut = root / "cut.wav"
        cut.write_bytes(path.read_bytes()[:-10])
        refuses(lambda: read_wav(cut), "cut short")
        # And one cut before its chunks even start.
        head = root / "head.wav"
        head.write_bytes(path.read_bytes()[:40])
        refuses(lambda: read_wav(head), "no `fmt `")

        # The spec.
        (root / "scene.toml").write_text('schema = 1\nid = "s"\n[[nodes]]\nid = "n"\nkind = "sound.wav"\n[nodes.config]\nasset = "tone.wav"\n', encoding="utf-8")
        good = '''
scene = "scene.toml"
seconds = 2
fps = 30
[[window]]
name = "the tone"
from = 0.2
to = 0.8
hz = 440
hz_tolerance = 20
rms = 0.566
rms_tolerance = 0.06
louder_than = "the tone"
'''
        spec_path = root / "good.av.toml"
        spec_path.write_text(good, encoding="utf-8")
        spec = load_spec(spec_path)
        expect((spec["seconds"], spec["fps"], spec["sample_rate"], spec["channels"]) == (2, 30, 48_000, 1), "defaults")
        (root / "clipping.av.toml").write_text(
            'scene = "scene.toml"\nallow_clipping = true\n[[window]]\nname = "w"\nfrom = 0\nto = 1\n',
            encoding="utf-8",
        )
        expect(load_spec(root / "clipping.av.toml")["allow_clipping"] is True, "overdriving on purpose is allowed")
        for broken, what in [
            ('seconds = 2\n', "`scene`"),
            ('scene = "missing.toml"\n', "no scene"),
            ('scene = "scene.toml"\nflavour = 1\n', "not something an a/v spec"),
            ('scene = "scene.toml"\n', "no `[[window]]`"),
            ('scene = "scene.toml"\nseconds = 0\n[[window]]\nname = "w"\nfrom = 0\nto = 1\n', "`seconds`"),
            ('scene = "scene.toml"\nseconds = 2\n[[window]]\nfrom = 0\nto = 1\n', "`name`"),
            ('scene = "scene.toml"\nseconds = 2\n[[window]]\nname = "w"\nfrom = 1\nto = 0\n', "`to` after `from`"),
            ('scene = "scene.toml"\nseconds = 2\n[[window]]\nname = "w"\nfrom = 0\nto = 3\n', "past the"),
            ('scene = "scene.toml"\nseconds = 2\n[[window]]\nname = "w"\nfrom = 0\nto = 1\nlouder_than = "nope"\n', "not a window"),
            ('scene = "scene.toml"\nseconds = 2\n[[window]]\nname = "w"\nfrom = 0\nto = 1\nwhy = 1\n', "not something a window can say"),
        ]:
            path_ = root / "broken.av.toml"
            path_.write_text(broken, encoding="utf-8")
            refuses(lambda path_=path_: load_spec(path_), what)

        # The checks, over a run that is right and one that is not.
        one_second = [0.8 * math.sin(2 * math.pi * 440.0 * i / 48_000) for i in range(96_000)]
        rows = [
            {"frame": index, "decision": "Render", "due_at": index / 30, "presented_at": index / 30, "offset_ms": 0.0}
            for index in range(60)
        ]
        spec_two = {
            "seconds": 2.0,
            "fps": 30.0,
            "sample_rate": 48_000,
            "channels": 1,
            "window": [{"name": "the tone", "from": 0.2, "to": 0.8, "hz": 440, "hz_tolerance": 20, "rms": 0.566, "rms_tolerance": 0.06}],
            "_stdout": "played 1 sound(s)\n  audio 96000, clock 96000 frames, drift 0 frame(s)\n",
        }
        results = check(spec_two, one_second, 48_000, rows)
        expect(all(holds for _, holds, _ in results), f"a good run: {[r for r in results if not r[1]]}")
        # Short by one sample: the length check fails.
        results = check(spec_two, one_second[:-1], 48_000, rows)
        expect(any(name.startswith("the sound is exactly") and not holds for name, holds, _ in results), "a lost sample")
        # A frame that was dropped.
        dropped = [dict(row) for row in rows]
        dropped[7]["decision"] = "Drop"
        expect(any("every frame was shown" in name and not holds for name, holds, _ in check(spec_two, one_second, 48_000, dropped)), "a dropped frame")
        # A frame late by more than a period.
        late = [dict(row) for row in rows]
        late[9]["offset_ms"] = 40.0
        expect(any("within one frame" in name and not holds for name, holds, _ in check(spec_two, one_second, 48_000, late)), "a late frame")
        # One frame missing.
        expect(any("a frame for every frame period" in name and not holds for name, holds, _ in check(spec_two, one_second, 48_000, rows[:-1])), "a missing frame")
        # The report's columns have to be each other's.
        for broken_rows, what in [
            ([dict(row, frame=0) for row in rows], "the report names its frames in order"),
            ([dict(row, presented_at=0.0) for row in rows if row["frame"]], "each row's clock, due time and offset agree"),
            ([dict(row, offset_ms=row["offset_ms"] + 5.0) for row in rows], "each row's clock, due time and offset agree"),
        ]:
            expect(
                any(what in name and not holds for name, holds, _ in check(spec_two, one_second, 48_000, broken_rows)),
                f"a report with broken columns is caught: {what}",
            )
        # And the drift is read where the binary writes it.
        for stdout, expected in [
            (spec_two["_stdout"], True),
            ("audio 96000, clock 96003 frames, drift 3 frame(s)", False),
            ("", False),
        ]:
            spec_drift = dict(spec_two, _stdout=stdout)
            found = [holds for name, holds, _ in check(spec_drift, one_second, 48_000, rows) if "the clock ended" in name]
            expect(found == [expected], f"drift from {stdout!r}: {found}")
        # Clipping is seen in both directions: a clipped positive sample reads
        # back one step below 1.0, which is exactly the case the first version
        # of this check missed.
        loud = [0.99] * 96_000
        loud[10] = 32767.0 / 32768.0
        expect(
            any("does not clip" in name and not holds for name, holds, _ in check(spec_two, loud, 48_000, rows)),
            "positive clipping is caught",
        )
        quiet = [0.5] * 96_000
        expect(
            any("does not clip" in name and holds for name, holds, _ in check(spec_two, quiet, 48_000, rows)),
            "no clipping is not reported as clipping",
        )
        # The wrong pitch in the window.
        wrong_pitch = [0.8 * math.sin(2 * math.pi * 880.0 * i / 48_000) for i in range(96_000)]
        expect(any("pitch" in name and not holds for name, holds, _ in check(spec_two, wrong_pitch, 48_000, rows)), "the wrong pitch")

        # The command is a list of arguments, never a shell line.
        command = play_command(Path("/tmp/a b;rm.toml"), Path("/tmp/o.wav"), Path("/tmp/f.csv"), spec_two)
        expect("/tmp/a b;rm.toml" in command, "the scene is one argument")
        expect(command[command.index("--seconds") + 1] == "2", "the seconds are passed")
        expect(shlex.join(command).count("'") >= 2, "the log line quotes what needs quoting")

    print(f"av-sync selftest: {checks} assertions passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("spec", type=Path, nargs="?", help="the a/v check spec to run")
    parser.add_argument("--out", type=Path, help="where the WAV, the frame report and the log go")
    parser.add_argument("--timeout", type=int, default=900, help="seconds `midori play` may take")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic, then exit")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.spec is None:
        parser.error("an a/v spec is required (or --selftest)")
    if args.timeout < 1:
        parser.error("--timeout must be at least one second")
    try:
        load_spec(args.spec)
        shutil.which("cargo")
        out = args.out or (
            Path(os.environ.get("CARGO_TARGET_DIR") or (ROOT / "target")) / "av" / args.spec.stem
        )
        if out.exists():
            shutil.rmtree(out)
        out.mkdir(parents=True)
    except Unusable as error:
        print(f"av-sync: {error}", file=sys.stderr)
        return EXIT_UNUSABLE
    except OSError as error:
        print(f"av-sync: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE

    return run(args.spec, out, args.timeout)


if __name__ == "__main__":
    raise SystemExit(main())
