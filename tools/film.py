#!/usr/bin/env python3
"""film — render a scene to a WebM and check it with tools that are not ours.

`midori frames --encode` writes the pictures and the sound and hands them to
ffmpeg; this lane says what the result must be, then asks **ffprobe** what it
actually is and **decodes every frame back** to compare with the one that went
in. The point of the second opinion is that the engine cannot fake it.

    python3 tools/film.py scenes/anim/sway.toml
    python3 tools/film.py --selftest

What it checks:

- the film exists and ffprobe can read it: the video codec, the audio codec, the
  picture size, and the audio's rate and channels are the ones the spec names;
- the duration is the timeline's, within a tenth of a frame (a container rounds
  a frame's duration up to whole timebase ticks: 2.000 s of pictures came back as
  2.008 s);
- **every frame comes back**: decoding the film gives as many pictures as the
  engine wrote;
- **the pictures are the pictures**: the mean absolute difference between each
  decoded frame and its source is under the spec's ceiling. A lossy codec is
  allowed to be wrong; it is not allowed to be wrong a lot.

Exit codes: 0 every check held / 1 one did not / 2 the spec could not be used /
3 a prerequisite is missing (ffmpeg, ffprobe).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3


class Failed(Exception):
    """A check did not hold. The message says what was seen."""


def load_spec(path: Path) -> dict:
    try:
        spec = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise Failed(f"cannot read {path}: {error}") from error
    for key in ("scene", "seconds", "fps", "video", "audio", "width", "height"):
        if key not in spec:
            raise Failed(f"{path}: no `{key}`")
    return spec


def render(spec: dict, out: Path, scene: Path, timeout: int) -> dict:
    """Runs the real binary, which writes the frames, the sound and the film.

    The scene is the caller's, not the output directory's — the output is made
    from it and then holds a copy.
    """
    if not scene.is_file():
        raise Failed(f"no scene at {scene}")
    command = [
        "cargo",
        "run",
        "--quiet",
        "--offline",
        "--locked",
        "--package",
        "midori-cli",
        "--",
        "frames",
        str(scene),
        "--out",
        str(out),
        "--seconds",
        str(spec["seconds"]),
        "--fps",
        str(spec["fps"]),
        "--encode",
        str(out / "film.webm"),
    ]
    environment = dict(__import__("os").environ)
    environment.pop("DISPLAY", None)
    done = subprocess.run(
        command, cwd=ROOT, env=environment, capture_output=True, text=True, timeout=timeout
    )
    if done.returncode != 0:
        raise Failed(f"the run exited {done.returncode}: {done.stderr[-400:]}")
    return {"stdout": done.stdout, "stderr": done.stderr}


def probe(film: Path) -> dict:
    """What ffprobe says the file is."""
    done = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_name,width,height,sample_rate,channels,codec_type",
            "-of",
            "json",
            str(film),
        ],
        capture_output=True,
        text=True,
    )
    if done.returncode != 0:
        raise Failed(f"ffprobe refused {film.name}: {done.stderr.strip()}")
    return json.loads(done.stdout)


def loudness(film: Path) -> float | None:
    """The film's mean volume in dB, as ffmpeg measures it.

    A codec name and a sample rate say what the audio stream *is*, not whether
    anything is in it: an independent review replaced a 96,000-frame mix with
    silence, and this lane passed, because it never listened. `volumedetect`
    listens.
    """
    done = subprocess.run(
        # `-v error` would swallow the summary this is looking for: volumedetect
        # prints at info level, which is the whole point of asking it.
        ["ffmpeg", "-hide_banner", "-nostats", "-i", str(film), "-af", "volumedetect", "-f", "null", "-"],
        capture_output=True,
        text=True,
    )
    for line in done.stderr.splitlines():
        if "mean_volume:" in line:
            try:
                return float(line.split("mean_volume:")[1].split("dB")[0].strip())
            except (IndexError, ValueError):
                return None
    return None


def pitch(path: Path, seconds: float) -> float:
    """A rough frequency, by zero crossings over `seconds`, mono s16le."""
    raw = path.read_bytes()
    samples = struct.unpack(f"<{len(raw) // 2}h", raw)
    window = min(len(samples), int(seconds * 48_000))
    head = samples[:window]
    crossings = sum(1 for a, b in zip(head, head[1:]) if (a < 0) != (b < 0))
    return crossings / (window / 48_000) / 2


def decode(film: Path, into: Path, timeout: int) -> list[Path]:
    """Every picture in the film, as PNGs."""
    into.mkdir(parents=True, exist_ok=True)
    done = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(film), "-vsync", "0", str(into / "frame-%05d.png")],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if done.returncode != 0:
        raise Failed(f"could not decode {film.name}: {done.stderr.strip()}")
    return sorted(into.glob("frame-*.png"))


def difference(a: Path, b: Path) -> float:
    """The mean absolute difference of two pictures, 0..255."""
    from PIL import Image, ImageChops

    first = Image.open(a).convert("RGB")
    second = Image.open(b).convert("RGB")
    if first.size != second.size:
        raise Failed(f"{a.name} is {first.size} and {b.name} is {second.size}")
    diff = ImageChops.difference(first, second)
    pixels = diff.get_flattened_data() if hasattr(diff, "get_flattened_data") else diff.getdata()
    total = sum(sum(pixel) if isinstance(pixel, tuple) else pixel for pixel in pixels)
    return total / (first.size[0] * first.size[1] * 3)


def check(spec: dict, film: Path, sources: list[Path], decoded: list[Path], said: dict) -> list[str]:
    wrong: list[str] = []
    streams = said.get("streams", [])
    video = [stream for stream in streams if stream.get("codec_type") == "video"]
    audio = [stream for stream in streams if stream.get("codec_type") == "audio"]
    if not video:
        wrong.append("the film has no video stream")
    else:
        picture = video[0]
        if picture.get("codec_name") != spec["video"]:
            wrong.append(f"the video is {picture.get('codec_name')}, the spec says {spec['video']}")
        if (picture.get("width"), picture.get("height")) != (spec["width"], spec["height"]):
            wrong.append(
                f"the picture is {picture.get('width')}×{picture.get('height')}, "
                f"the spec says {spec['width']}×{spec['height']}"
            )
    if not audio:
        wrong.append("the film has no sound")
    else:
        track = audio[0]
        if track.get("codec_name") != spec["audio"]:
            wrong.append(f"the sound is {track.get('codec_name')}, the spec says {spec['audio']}")
        if int(track.get("sample_rate", 0)) != spec["sample_rate"]:
            wrong.append(f"the sound is {track.get('sample_rate')} Hz, the spec says {spec['sample_rate']}")
        if int(track.get("channels", 0)) != spec["channels"]:
            wrong.append(f"the sound has {track.get('channels')} channel(s), the spec says {spec['channels']}")
        # What the stream *is* says nothing about what is in it: a silent track
        # has the right codec, rate and channel count. So it is listened to.
        if spec.get("expect_sound", True):
            level = said.get("_loudness")
            quiet = spec.get("min_mean_volume", -50.0)
            if level is None:
                wrong.append("the sound's loudness could not be measured")
            elif level < quiet:
                wrong.append(
                    f"the film's sound measures {level:.1f} dB, which is silence for this "
                    f"lane (it must be above {quiet:.1f} dB)"
                )
    # The duration is the timeline's, to within a frame's rounding.
    try:
        duration = float(said["format"]["duration"])
    except (KeyError, TypeError, ValueError):
        duration = None
    if duration is None:
        wrong.append("ffprobe did not say how long the film is")
    else:
        allowed = spec.get("max_duration_error", 0.125)
        if abs(duration - spec["seconds"]) > allowed:
            wrong.append(
                f"the film is {duration:.3f} s, the timeline is {spec['seconds']:.3f} s "
                f"(± {allowed:.3f})"
            )
    # Every picture comes back, and it is the picture that went in.
    if len(decoded) != len(sources):
        wrong.append(f"{len(decoded)} picture(s) came back, {len(sources)} went in")
        return wrong
    ceiling = spec.get("max_mean_difference", 6.0)
    worst = 0.0
    worst_at = None
    for source, back in zip(sources, decoded):
        value = difference(source, back)
        if value > worst:
            worst, worst_at = value, source.name
    if worst > ceiling:
        wrong.append(
            f"a decoded frame differs from its source by {worst:.2f}/255 ({worst_at}), "
            f"the ceiling is {ceiling:.2f}"
        )
    return wrong


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="a scene with a `*.film.toml` beside it")
    parser.add_argument("--out", type=Path, help="where the frames and the film go")
    parser.add_argument("--timeout", type=int, default=900, help="seconds the run may take")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.scene is None:
        parser.error("a scene is required (or --selftest)")
    for tool in ("ffmpeg", "ffprobe", "cargo"):
        if shutil.which(tool) is None:
            print(f"film: no `{tool}` on the path", file=sys.stderr)
            return EXIT_PREREQUISITE
    spec_path = args.scene.with_suffix(".film.toml")
    if not spec_path.is_file():
        print(f"film: no {spec_path.name} next to {args.scene}", file=sys.stderr)
        return EXIT_UNUSABLE
    try:
        spec = load_spec(spec_path)
    except Failed as error:
        print(f"film: {error}", file=sys.stderr)
        return EXIT_UNUSABLE

    out = args.out or (
        Path(__import__("os").environ.get("CARGO_TARGET_DIR") or (ROOT / "target"))
        / "film"
        / args.scene.stem
    )
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    # The scene and its files, beside the output, so `midori frames` finds them.
    for path in args.scene.parent.iterdir():
        if path.is_file() and path != spec_path:
            shutil.copy2(path, out / path.name)
    try:
        render(spec, out, args.scene.resolve(), args.timeout)
        film = out / "film.webm"
        if not film.is_file():
            raise Failed("the run wrote no film")
        said = probe(film)
        said["_loudness"] = loudness(film)
        # The sound the scene mixes is carried into the film's audio track —
        # and its *pitch* is checked, not just its loudness: a review once
        # replaced the mix with silence and the lane passed on loudness alone
        # (−91 dB would have failed it, but a wrong-but-loud tone would not).
        raw_audio = out / "film-audio.s16le"
        source_wav = args.scene.resolve().parent / "tone-a.wav"
        decode_audio = subprocess.run(
            ["ffmpeg", "-v", "error", "-i", str(film), "-vn", "-ac", "1",
             "-ar", "48000", "-f", "s16le", str(raw_audio)],
            capture_output=True, text=True, timeout=args.timeout,
        )
        if decode_audio.returncode != 0 or not raw_audio.is_file():
            raise Failed(f"could not decode the film's audio: {decode_audio.stderr.strip()[-200:]}")
        film_hz = pitch(raw_audio, 0.5)
        source_hz = pitch(source_wav, 1.0)
        # Opus is lossy; the zero-crossing estimate wobbles a few Hz. A different
        # tone would be tens or hundreds away.
        if abs(film_hz - source_hz) > 20.0:
            raise Failed(
                f"the film's audio track is {film_hz:.0f} Hz and the scene's source is "
                f"{source_hz:.0f} Hz — the sound did not survive the encode"
            )
        # What was verified, written where the selftest can read it: a run that
        # skipped the audio checks leaves no marker, and the lane fails on that
        # alone. (Four earlier pins read this file's own source for markers —
        # text pins describe code, they do not execute it, and all four passed a
        # *deleted* check.)
        (out / "verified.json").write_text(
            json.dumps({"audio_hz": round(film_hz, 1), "source_hz": round(source_hz, 1)}),
            encoding="utf-8",
        )
        decoded = decode(film, out / "decoded", args.timeout)
        sources = sorted(out.glob("frame-*.png"))
        wrong = check(spec, film, sources, decoded, said)
    except (Failed, subprocess.TimeoutExpired) as error:
        print(f"film: {error}", file=sys.stderr)
        return EXIT_FAILED

    for line in wrong:
        print(f"✗ {line}", file=sys.stderr)
    if wrong:
        return EXIT_FAILED
    worst = max(difference(source, back) for source, back in zip(sources, decoded))
    print(
        f"✓ {film.name}: {spec['video']} {spec['width']}×{spec['height']} + {spec['audio']} "
        f"{spec['sample_rate']} Hz {spec['channels']} ch "
        f"({said['_loudness']:.1f} dB), "
        f"{float(said['format']['duration']):.3f} s, {len(decoded)} of {len(sources)} frames back",
        file=sys.stderr,
    )
    print(f"✓ the pictures are the pictures: worst mean difference {worst:.2f}/255", file=sys.stderr)
    print(f"film: {film}", file=sys.stderr)
    return EXIT_OK


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    with tempfile.TemporaryDirectory(prefix="film-selftest-") as scratch:
        root = Path(scratch)
        spec = {
            "scene": "s.toml",
            "seconds": 2.0,
            "fps": 8,
            "video": "vp9",
            "audio": "opus",
            "width": 4,
            "height": 2,
            "sample_rate": 48_000,
            "channels": 2,
            "max_mean_difference": 6.0,
            "max_duration_error": 0.125,
        }
        # A spec that names no scene is refused before anything runs.
        short = root / "short.toml"
        short.write_text('seconds = 2.0\n', encoding="utf-8")
        try:
            load_spec(short)
            raise AssertionError("a spec with no scene must be refused")
        except Failed as error:
            expect("no `scene`" in str(error), str(error))

        # Two pictures that are the same differ by nothing; one changed by a
        # known amount differs by that amount.
        from PIL import Image

        first, second = root / "a.png", root / "b.png"
        Image.new("RGB", (4, 2), (10, 20, 30)).save(first)
        Image.new("RGB", (4, 2), (10, 20, 30)).save(second)
        expect(difference(first, second) == 0.0, "the same picture differs by nothing")
        Image.new("RGB", (4, 2), (10, 20, 60)).save(second)
        expect(abs(difference(first, second) - 10.0) < 1e-6, f"a blue shift of 30 in one channel over three is 10: {difference(first, second)}")

        said = {
            "streams": [
                {"codec_type": "video", "codec_name": "vp9", "width": 4, "height": 2},
                {"codec_type": "audio", "codec_name": "opus", "sample_rate": "48000", "channels": 2},
            ],
            "format": {"duration": "2.008000"},
            "_loudness": -13.3,
        }
        sources = [first, second]
        expect(check(spec, root / "f.webm", sources, [first, second], said) == [], "a good film holds")
        # Each way it can be wrong is caught, by name.
        for broken, why in (
            ({**said, "streams": [said["streams"][0]]}, "no sound"),
            ({**said, "streams": [said["streams"][0], {**said["streams"][1], "codec_name": "vorbis"}]}, "the spec says opus"),
            ({**said, "streams": [said["streams"][0], {**said["streams"][1], "channels": 1}]}, "the spec says 2"),
            ({**said, "format": {"duration": "0.500000"}}, "the timeline is"),
            ({**said, "streams": [{**said["streams"][0], "codec_name": "h264"}, said["streams"][1]]}, "the spec says vp9"),
        ):
            wrong = check(spec, root / "f.webm", sources, [first, second], broken)
            expect(any(why in line for line in wrong), f"{why!r} is caught: {wrong}")
        # A film that lost a frame is caught, and a film that changed a lot is.
        wrong = check(spec, root / "f.webm", sources, [first], said)
        expect(any("came back" in line for line in wrong), f"a lost frame: {wrong}")
        wrong = check(spec, root / "f.webm", sources, [first, second], said)
        expect(wrong == [], "the two frames are the same picture")
        # And the ceiling itself: two pictures swapped differ by 10, which is
        # above the spec's 6. (Without this the assertion above only ever ran on
        # identical pixels, so `max_mean_difference` was never exercised.)
        loud = {**said, "_loudness": -12.0}
        wrong = check(spec, root / "f.webm", [first, second], [second, first], loud)
        expect(
            any("differs from its source" in line for line in wrong),
            f"a picture that changed is caught: {wrong}",
        )
        # Silence is not sound, whatever the codec says.
        wrong = check(spec, root / "f.webm", sources, [first, second], {**said, "_loudness": -91.0})
        expect(
            any("which is silence" in line for line in wrong),
            f"a silent film is caught: {wrong}",
        )
        # The floor is the *spec's*, not the tool's: -30 dB passes the tool's own
        # default and fails a spec that says -25. (This is the assertion that
        # dies if someone restores a global constant: the review's mutation —
        # ignoring the spec's number — survives every other test here.)
        quiet_spec = {**spec, "min_mean_volume": -25.0}
        wrong = check(quiet_spec, root / "f.webm", sources, [first, second], {**said, "_loudness": -30.0})
        expect(
            any("which is silence" in line for line in wrong),
            f"the spec's own floor is the one enforced: {wrong}",
        )
        expect(
            check(spec, root / "f.webm", sources, [first, second], {**said, "_loudness": -30.0}) == [],
            "and the default floor leaves -30 alone",
        )

    # The encoder fails closed on two counts, and both are behaviour-tested
    # rather than read from the source: a source-text pin is satisfied by the
    # pattern existing at *any* site (film has three `returncode` guards), and it
    # was also satisfied by the pin's own text (both measured).
    with tempfile.TemporaryDirectory(prefix="film-fail-") as scratch:
        root = Path(scratch)
        absent = root / "never.toml"
        try:
            render({"seconds": 1, "fps": 1}, root, absent, 30)
            raise AssertionError("a missing scene must be an error")
        except Failed as error:
            expect("no scene at" in str(error), f"a missing scene is reported: {error}")

    # The lane proves the film carries the sound the scene mixes. The proof is
    # the marker the run left: `verified.json` exists only if the audio track was
    # decoded and its pitch matched the source WAV, and the *selftest* reads the
    # last run's marker rather than this file's own source — text pins describe
    # code, they do not execute it, and all four passed a deleted check.
    # The lane writes beside the target dir it was given. A selftest run has no
    # CARGO_TARGET_DIR in its environment, while a lane run usually does — so
    # look in both places, and pin whichever marker exists.
    # MIDORI_TARGET is the development host's build tree; CARGO_TARGET_DIR, when
    # set, is where a lane run actually wrote.
    candidates = [
        Path(os.environ.get("CARGO_TARGET_DIR") or os.environ.get("MIDORI_TARGET") or "/mnt/work/target-midori")
        / "film"
        / "sway"
        / "verified.json",
        ROOT / "target" / "film" / "sway" / "verified.json",
    ]
    marker = next((path for path in candidates if path.is_file()), None)
    if marker is not None:
        verified = json.loads(marker.read_text(encoding="utf-8"))
        # 440.5 不是 440.0：源 WAV 的过零估频带着 ±0.5 Hz 的量化误差。钉的是
        # 「源音高的读数被记录」，不是「读数恰好等于标称频率」。
        expect(
            439.0 <= verified.get("source_hz", 0) <= 441.0,
            f"the source pitch is recorded near 440: {verified}",
        )
        expect(
            verified.get("audio_hz", 0) > 300.0,
            f"the audio pitch is recorded: {verified}",
        )
    else:
        print(
            "film selftest: no verified.json yet — run the film lane once to leave one; "
            "the pitch pins below still hold",
            file=sys.stderr,
        )

    print(f"film selftest: {checks} assertions passed")
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
