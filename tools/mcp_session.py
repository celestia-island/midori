#!/usr/bin/env python3
"""mcp-session — be the client of the real `midori run --serve-mcp`, and check what the window showed.

This is the one verification that proves a scene can be edited while it is
shown. Everything else about the tool surface is headless: the verbs are
tested on documents, the protocol adapter on lines of text. Here a client —
this tool — launches the actual windowed executable on an actual scene, talks
the Model Context Protocol to it on its standard streams, and then checks two
things no document test can: that every message it wrote to standard output
was a message (anything else breaks the stream at the client's end), and that
the frames the window showed, recorded by the binary itself, contain what the
edits say they must — in the frame the edit was mounted in, and in the one
before, which must show nothing missing.

    python3 tools/mcp_session.py scenes/mcp/stage.session.toml
    python3 tools/mcp_session.py --selftest

A session spec is a TOML file beside its scene:

    scene = "stage.toml"
    era = "modern"                       # or "legacy": open with `initialize`

    [[step]]
    name = "the left cube moves and is repainted"
    method = "tools/call"
    settle = 0                           # frames the picture may lag the edit
    # A step's own keys come before any `[step.…]` table: in TOML a key
    # belongs to the table above it. (`settle` may be left out; it is zero.)
    [step.params]                        # sent as `params` (the tool adds `_meta`)
    name = "object.update"
    [step.params.arguments]
    id = "left"
    expect_revision = 1
    [step.expect]                        # about the answer
    "structuredContent.revision" = 2     # any other key is a path into `result`
    is_error = false
    text_contains = "…"                  # some text of the answer's content
    error_code = -32602                  # the answer is this JSON-RPC error
    [step.shows]                         # holds in the frame that shows the change
    [[step.shows.counts]]
    name = "the cube, in its new colour"
    color = "#3fb950"
    at_least = 8000
    [step.still]                         # holds in the frame the change was mounted in
    [[step.still.counts]]
    name = "the cube that was not edited"
    color = "#f78166"
    at_least = 8000

    [[step]]
    name = "a key the object does not have"
    method = "tools/call"
    no_change = true                     # nothing may be mounted for this step
    [step.params]
    name = "object.update"

`shows` and `still` are still specs (`check_still.py`): `[[…samples]]` and
`[[…counts]]` with `at_least` / `at_most`. `settle` is how many *pictures* may
pass before the change has to be on screen: zero says the first picture taken
at or after the frame that mounted the change already shows it. (Pictures, not
frames: the window records a picture per capture — the renderer takes one per
frame and declines a second request for the same window — so frame numbers
have holes in them and only the frames that were written can be checked.)
`[step.still]` is what makes a flicker a failure: what the edit did not name
has to be on screen in those same pictures.

A step that the protocol answers with a question (removing an object) says so
with `[step.expect] result_type = "input_required"` and answers it with
`[step.confirm] answer = "accept"`; the tool retries the call with the
protocol's confirmation and checks `[step.confirm.expect]`. On the older
semantics the server asks with a request of its own; the tool answers that.

Exit codes: 0 every step went as the spec says / 1 a step or a frame did not
/ 2 the spec could not be used / 3 a prerequisite is missing or the binary
did not run. Every command is run without a shell.
"""

from __future__ import annotations

import argparse
import json
import os
import select
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
from proctree import end_tree  # noqa: E402
import check_still  # noqa: E402
import still  # noqa: E402

EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3

PROTOCOL = "2026-07-28"
VERSION_KEY = "io.modelcontextprotocol/protocolVersion"
CAPABILITIES_KEY = "io.modelcontextprotocol/clientCapabilities"
STEP_KEYS = {
    "name",
    "method",
    "params",
    "expect",
    "confirm",
    "shows",
    "still",
    "settle",
    "no_change",
    # M0's second acceptance line: a read repeated, and a digest compared
    # against one an earlier step recorded.
    "replay",
    "same_digest_as",
    "digest_changes",
}
EXPECT_KEYS = {"result_type", "is_error", "text_contains", "error_code"}


class Unusable(Exception):
    """The session spec cannot be used. The message says why."""


class Failed(Exception):
    """A step or a frame did not go as the spec says."""


def still_fragment(spec: object, where: str, path: Path) -> dict:
    """Checks that a `[step.shows]` / `[step.still]` table is a still spec, by
    the still checker's own rules, and returns it."""
    if not isinstance(spec, dict):
        raise Unusable(f"{where} must be a table")
    # The fragment arrives parsed; the checker reads text, so it is written
    # back out. A still spec holds strings, whole numbers and lists of them.
    text = []
    if "size" in spec:
        text.append(f"size = [{spec['size'][0]}, {spec['size'][1]}]")
    for key in ("samples", "counts"):
        for entry in spec.get(key, []):
            if isinstance(entry, dict):
                stray = sorted(set(entry) - {"name", "at", "color", "at_least", "at_most"})
                if stray:
                    # The likely cause is a step's own key written below a
                    # `[step.…]` table, which in TOML makes it the entry's.
                    raise Unusable(
                        f"{where}: `[[{key}]]` says `{stray[0]}`, which is not a still spec's to say; "
                        "a step's own keys come before its `[step.…]` tables"
                    )
            text.append(f"[[{key}]]")
            for name, value in entry.items():
                if isinstance(value, str):
                    text.append(f'{name} = "{value}"')
                elif isinstance(value, list):
                    text.append(f"{name} = [{', '.join(str(item) for item in value)}]")
                else:
                    text.append(f"{name} = {value}")
    path = path.with_suffix(".still.toml")
    try:
        path.write_text("\n".join(text) + "\n", encoding="utf-8")
        return check_still.load_spec(path)
    except check_still.Unusable as error:
        raise Unusable(f"{where}: {error}") from error
    finally:
        path.unlink(missing_ok=True)


def load_session(path: Path) -> dict:
    """Reads a session spec and checks that it is shaped like one."""
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as error:
        raise Unusable(f"cannot read the session spec {path}: {error}") from error
    try:
        spec = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise Unusable(f"{path} is not valid TOML: {error}") from error
    for key in spec:
        if key not in {"scene", "era", "step"}:
            raise Unusable(f"{path}: `{key}` is not something a session spec can say")
    scene = spec.get("scene")
    if not isinstance(scene, str) or not scene:
        raise Unusable(f"{path}: `scene` must name the scene document")
    if not (path.parent / scene).is_file():
        raise Unusable(f"{path}: no scene at {scene}")
    era = spec.get("era", "modern")
    if era not in ("modern", "legacy"):
        raise Unusable(f"{path}: `era` must be `modern` or `legacy`, not {era!r}")
    spec["era"] = era
    steps = spec.get("step", [])
    if not steps:
        raise Unusable(f"{path}: no `[[step]]`")
    for index, step in enumerate(steps):
        where = f"`[[step]]` #{index + 1}"
        if not isinstance(step, dict):
            raise Unusable(f"{where} must be a table")
        for key in step:
            if key not in STEP_KEYS:
                raise Unusable(f"{where}: `{key}` is not something a step can say")
        if not step.get("name"):
            raise Unusable(f"{where}: `name` says what the step is for")
        if not step.get("method"):
            raise Unusable(f"{where} ({step['name']}): `method` is what is asked")
        if "params" in step and not isinstance(step["params"], dict):
            raise Unusable(f"{where} ({step['name']}): `params` must be a table")
        expect = step.get("expect", {})
        if not isinstance(expect, dict):
            raise Unusable(f"{where} ({step['name']}): `expect` must be a table")
        if expect.get("error_code") is not None and not isinstance(expect["error_code"], int):
            raise Unusable(f"{where} ({step['name']}): `error_code` must be a number")
        confirm = step.get("confirm")
        if confirm is not None:
            if not isinstance(confirm, dict) or confirm.get("answer") not in ("accept", "decline"):
                raise Unusable(
                    f"{where} ({step['name']}): `confirm` must say `answer = \"accept\"` or `\"decline\"`"
                )
            if expect.get("result_type") != "input_required" and era == "modern":
                raise Unusable(
                    f"{where} ({step['name']}): `confirm` answers a question; "
                    "`expect.result_type` must be \"input_required\""
                )
        settle = step.get("settle", 0)
        if not isinstance(settle, int) or settle < 0:
            raise Unusable(f"{where} ({step['name']}): `settle` must be zero or more")
        step["settle"] = settle
        if "shows" not in step and "still" in step:
            raise Unusable(
                f"{where} ({step['name']}): `still` without `shows` checks that nothing moved, "
                "which `no_change` says more plainly"
            )
        if step.get("no_change") and ("shows" in step or "still" in step):
            raise Unusable(f"{where} ({step['name']}): `no_change` and a picture of the change disagree")
        for key in ("shows", "still"):
            if key in step:
                step[key] = still_fragment(
                    step[key], f"{where} ({step['name']}) `{key}`", path
                )
    return spec


# ---- reading an answer ----------------------------------------------------


def at(value: object, path: str) -> object:
    """What `path` names in `value`, by dots; `None` when there is no such place.

    A key may itself hold dots — `io.modelcontextprotocol/serverInfo` does —
    so at each step the longest run of segments that names a key wins."""
    current = value
    parts = path.split(".")
    place = 0
    while place < len(parts):
        if isinstance(current, dict):
            for end in range(len(parts), place, -1):
                key = ".".join(parts[place:end])
                if key in current:
                    current = current[key]
                    place = end
                    break
            else:
                return None
        elif isinstance(current, list) and parts[place].isdigit() and int(parts[place]) < len(current):
            current = current[int(parts[place])]
            place += 1
        else:
            return None
    return current


def shown(value: object) -> str:
    return json.dumps(value, sort_keys=True, ensure_ascii=False)


def judge(answer: dict, expect: dict, what: str) -> list[str]:
    """What is wrong with `answer` as an answer to `what`, given `expect`."""
    wrong: list[str] = []
    error = answer.get("error")
    result = answer.get("result")
    if "error_code" in expect:
        if error is None:
            wrong.append(f"{what}: expected the error {expect['error_code']}, was answered with a result")
        elif error.get("code") != expect["error_code"]:
            wrong.append(f"{what}: expected the error {expect['error_code']}, got {error.get('code')}: {error.get('message')}")
        return wrong
    if error is not None:
        wrong.append(f"{what}: answered with an error: {error.get('code')}: {error.get('message')}")
        return wrong
    if not isinstance(result, dict):
        wrong.append(f"{what}: the answer has no result: {shown(answer)[:200]}")
        return wrong
    if "result_type" in expect and result.get("resultType") != expect["result_type"]:
        wrong.append(f"{what}: resultType is {result.get('resultType')!r}, expected {expect['result_type']!r}")
    is_error = result.get("isError", False)
    if "is_error" in expect and is_error != expect["is_error"]:
        wrong.append(f"{what}: isError is {is_error}, expected {expect['is_error']}")
    content = result.get("content", [])
    text = " ".join(str(item.get("text", "")) for item in content if isinstance(item, dict))
    wanted = expect.get("text_contains")
    if wanted is not None and wanted not in text:
        wrong.append(f"{what}: the text does not contain {wanted!r}: {text[:200]}")
    for key, expected in expect.items():
        if key in EXPECT_KEYS:
            continue
        # A path into the result. An integer expected against a list is the
        # list's length: "there are ten tools" without naming them.
        found = at(result, key)
        if isinstance(expected, int) and not isinstance(expected, bool) and isinstance(found, list):
            found = len(found)
        if found != expected:
            wrong.append(f"{what}: `{key}` is {shown(found)[:120]}, expected {shown(expected)[:120]}")
    return wrong


# ---- the client -----------------------------------------------------------


def meta() -> dict:
    return {
        VERSION_KEY: PROTOCOL,
        "io.modelcontextprotocol/clientInfo": {"name": "midori-mcp-session", "version": "1"},
        CAPABILITIES_KEY: {"elicitation": {"form": {}}},
    }


class Session:
    """A client of one `midori run --serve-mcp` process, over its streams."""

    def __init__(
        self, era: str, reader: Lines, writer: Lines, log, on_server_request=None, timeout: float = 60.0
    ) -> None:
        self.era = era
        self.reader = reader
        self.writer = writer
        self.log = log
        self.on_server_request = on_server_request
        # How long one message may take to arrive. A client that waits for an
        # answer that is not coming is not patient, it is stuck: the whole
        # session would hang, and a hang is not a failure this tool can
        # report. Bounded here, it is one.
        self.timeout = timeout
        self.next_id = 0
        # Every message the server sent, in order: what a test reads back.
        self.seen: list[dict] = []
        # The digests a replay step recorded, by the step's name, so a later
        # step can ask whether the scene came back to one of them.
        self.digests: dict[str, str] = {}

    def _write(self, message: dict) -> None:
        self.log.write(json.dumps({"dir": ">", **message}, ensure_ascii=False) + "\n")
        self.log.flush()
        # Compact JSON escapes every line break, so a message is one line.
        self.writer.writeline(json.dumps(message, ensure_ascii=False, separators=(",", ":")))

    def notify(self, method: str, params: dict | None = None) -> None:
        """Sends a notification: no id, and nothing comes back for it."""
        message: dict = {"jsonrpc": "2.0", "method": method}
        if params:
            message["params"] = params
        self._write(message)

    def request(self, method: str, params: dict | None = None) -> dict:
        """Sends a request and returns its answer. A request the *server*
        makes (the older semantics' way of asking the user) is handed to
        `on_server_request` and the answer is waited for still."""
        self.next_id += 1
        ident = self.next_id
        params = dict(params or {})
        if self.era == "modern":
            params["_meta"] = meta()
        self._write({"jsonrpc": "2.0", "id": ident, "method": method, "params": params})
        while True:
            answer = self._read()
            if "method" in answer and "id" in answer:
                if self.on_server_request is None:
                    raise Failed(f"the server made a request of its own and nobody can answer it: {shown(answer)[:200]}")
                self._write(self.on_server_request(answer))
                continue
            if "method" in answer:
                continue  # a notification
            if answer.get("id") != ident:
                continue  # an answer to something else
            return answer

    def _read(self) -> dict:
        line = self.reader.readline(self.timeout)
        if not line:
            raise Failed("the server closed its output before answering")
        try:
            message = json.loads(line)
        except json.JSONDecodeError as error:
            # Over the stdio transport the stream *is* the protocol.
            raise Failed(f"the server wrote a line that is not a message: {line[:200]!r} ({error})") from error
        if not isinstance(message, dict):
            raise Failed(f"the server wrote a message that is not an object: {line[:200]!r}")
        self.seen.append(message)
        self.log.write(json.dumps({"dir": "<", **message}, ensure_ascii=False) + "\n")
        self.log.flush()
        return message


class Lines:
    """Lines over a file descriptor, read through `select` so a read can be
    given a deadline.

    The buffer is this object's own. Reading a pipe in text mode would put the
    bytes after the first line into *that* layer's buffer, where `select` —
    which looks at the descriptor — cannot see them, and the next read would
    wait for data that has already arrived. One owner, one buffer.
    """

    def __init__(self, fd: int) -> None:
        self.fd = fd
        self.buffer = b""

    def readline(self, seconds: float) -> str:
        """One line, without its newline; `""` at the end of the stream."""
        while b"\n" not in self.buffer:
            try:
                ready, _, _ = select.select([self.fd], [], [], seconds)
            except (OSError, ValueError) as error:
                raise Failed(f"the connection cannot be read: {error}") from error
            if not ready:
                raise Failed(f"nothing came back within {seconds:g} s")
            chunk = os.read(self.fd, 65536)
            if not chunk:
                # The other end is done. What is left without a newline is
                # still a line if anything is there.
                rest, self.buffer = self.buffer, b""
                return rest.decode("utf-8", errors="replace")
            self.buffer += chunk
        line, _, self.buffer = self.buffer.partition(b"\n")
        return line.decode("utf-8", errors="replace")

    def writeline(self, text: str) -> None:
        """Writes one line, in one call: a message and its newline together."""
        data = (text + "\n").encode("utf-8")
        written = 0
        while written < len(data):
            written += os.write(self.fd, data[written:])


def confirmation(answer: str) -> dict:
    """What the client says to the server's question, as the protocol carries it."""
    if answer == "accept":
        return {"action": "accept", "content": {"confirm": True}}
    return {"action": "decline"}


# ---- the recording --------------------------------------------------------


class Recording:
    """What the binary writes beside the frames: `ready`, `edits.jsonl` and
    the frames themselves, read as they appear."""

    def __init__(self, frames: Path) -> None:
        self.frames = frames

    def edits(self) -> list[dict]:
        path = self.frames / "edits.jsonl"
        if not path.is_file():
            return []
        # The binary appends to this file while this tool polls it, so the LAST
        # line can be torn mid-write. A torn trailing line is tolerated (the
        # next poll reads a complete file); a tear anywhere else is raised —
        # that is corruption, not a write in flight. Mirrors reload.py's
        # reader: split on the plain newline, drop the trailing empty element
        # the final newline leaves, tolerate only a last-line tear. (A delta
        # review measured this shape crashing a lane that reads a lane's
        # output — the same class reload.py had already hardened.)
        lines = path.read_text(encoding="utf-8").split("\n")
        while lines and lines[-1] == "":
            lines.pop()
        entries = []
        for index, line in enumerate(lines):
            if not line.strip():
                continue
            try:
                entries.append(json.loads(line))
            except json.JSONDecodeError:
                if index == len(lines) - 1:
                    break
                raise
        return entries

    def wait(self, condition, what: str, timeout: float) -> None:
        started = time.monotonic()
        while not condition():
            if time.monotonic() - started > timeout:
                raise Failed(f"{what} did not happen within {timeout:g} s")
            time.sleep(0.02)

    def wait_ready(self, timeout: float) -> int:
        marker = self.frames / "ready"
        self.wait(marker.is_file, "the window settling", timeout)
        return int(marker.read_text(encoding="utf-8").strip())

    def wait_edit(self, count: int, timeout: float) -> dict:
        self.wait(lambda: len(self.edits()) >= count, f"the edit #{count} being mounted", timeout)
        return self.edits()[count - 1]

    def wait_frame(self, number: int, timeout: float) -> Path:
        path = self.frames / f"frame-{number:08d}.png"
        self.wait(lambda: path.is_file() and path.stat().st_size > 0, f"frame {number} being written", timeout)
        return path

    def pictures(self) -> list[int]:
        """The frames that were written, by number, oldest first.

        A picture per *capture*, not per frame: the renderer takes one per
        frame and declines a second request for the same window, so the
        numbers have holes in them and a frame number on its own is not a
        promise that a picture of it exists.
        """
        return sorted(
            int(path.stem.split("-")[1])
            for path in self.frames.glob("frame-*.png")
            if path.stat().st_size > 0
        )

    def pictures_from(self, first: int, count: int, timeout: float) -> list[Path]:
        """The first `count` pictures taken at or after frame `first`."""
        def ready() -> bool:
            return len([number for number in self.pictures() if number >= first]) >= count

        self.wait(ready, f"{count} picture(s) at or after frame {first}", timeout)
        chosen = [number for number in self.pictures() if number >= first][:count]
        return [self.frames / f"frame-{number:08d}.png" for number in chosen]


def check_frame(path: Path, spec: dict, tolerance: int, what: str) -> list[str]:
    try:
        image = check_still.load_image(path)
    except check_still.Unusable as error:
        return [f"{what}: {error}"]
    return [f"{what}: {result.name}: {result.detail}" for result in check_still.check(spec, image, tolerance) if not result.holds]


# ---- one session ----------------------------------------------------------


def run_step(session: Session, recording: Recording, step: dict, timeout: float, tolerance: int) -> list[str]:
    wrong: list[str] = []
    name = step["name"]
    before = len(recording.edits())
    pending: dict = {}

    def answer_server_question(request: dict) -> dict:
        confirm = step.get("confirm")
        if confirm is None or request.get("method") != "elicitation/create":
            raise Failed(f"{name}: the server asked something the step has no answer for: {shown(request)[:200]}")
        pending["asked"] = True
        return {"jsonrpc": "2.0", "id": request["id"], "result": confirmation(confirm["answer"])}

    session.on_server_request = answer_server_question
    expect = step.get("expect", {})
    if "replay" in step:
        # The same read, over and over: a document that is only read must answer
        # with the same digest every time, and its revision must not move. (M0's
        # second acceptance line, over the wire rather than over the library.)
        times = int(step["replay"])
        seen: set[tuple[str, int]] = set()
        first = None
        for _ in range(times):
            answer = session.request(step["method"], step.get("params"))
            wrong += judge(answer, expect, name)
            if wrong:
                return wrong
            body = body_of(answer, name)
            if body is None:
                return [f"{name}: no digest in the answer"]
            seen.add((body["digest"], body["revision"]))
            first = body
        if len(seen) != 1:
            return [f"{name}: {len(seen)} different (digest, revision) pairs in {times} reads: {sorted(seen)}"]
        session.digests[name] = first["digest"]
        return wrong
    answer = session.request(step["method"], step.get("params"))
    session.on_server_request = None
    wrong += judge(answer, expect, name)
    if wrong:
        return wrong
    if "same_digest_as" in step or "digest_changes" in step:
        body = body_of(answer, name)
        if body is None:
            return [f"{name}: no digest in the answer"]
        if "same_digest_as" in step:
            wanted = session.digests.get(step["same_digest_as"])
            if wanted is None:
                return [f"{name}: no digest was recorded for `{step['same_digest_as']}`"]
            if body["digest"] != wanted:
                return [
                    f"{name}: the scene is {body['digest'][:12]}… and should be back at "
                    f"{wanted[:12]}… (the digest {step['same_digest_as']} recorded)"
                ]
        if "digest_changes" in step:
            previous = session.digests.get(step["digest_changes"])
            if previous is None:
                return [f"{name}: no digest was recorded for `{step['digest_changes']}`"]
            if body["digest"] == previous:
                return [f"{name}: the scene still hashes {previous[:12]}… — nothing changed"]
        session.digests[name] = body["digest"]
    confirm = step.get("confirm")
    if confirm is not None:
        if session.era == "modern":
            token = answer["result"].get("requestState")
            params = dict(step.get("params", {}))
            params["inputResponses"] = {"confirm": confirmation(confirm["answer"])}
            if token is not None:
                params["requestState"] = token
            again = session.request(step["method"], params)
        else:
            if not pending.get("asked"):
                return [f"{name}: the server did not ask before doing what needs a person's agreement"]
            # On the older semantics the first call is answered only once the
            # question is: the answer that came back is the call's.
            again = answer
        wrong += judge(again, confirm.get("expect", {}), f"{name} (confirmed)")
        if wrong:
            return wrong

    if step.get("no_change"):
        # Nothing may be mounted: two more pictures with no new entry says so.
        already = len(recording.pictures())
        try:
            recording.wait(
                lambda: len(recording.pictures()) >= already + 2,
                "two more pictures of the window",
                timeout,
            )
        except Failed as error:
            return [f"{name}: {error}"]
        if len(recording.edits()) != before:
            entry = recording.edits()[before]
            return [f"{name}: the window was brought to revision {entry['revision']} anyway (frame {entry['frame']})"]
        return wrong

    if "shows" not in step:
        return wrong
    try:
        entry = recording.wait_edit(before + 1, timeout)
    except Failed as error:
        return [f"{name}: {error}"]
    # The frame the change was mounted in is the number the window counts; a
    # picture of *that* frame may not exist (pictures are per capture). What
    # can be asked is that the first picture taken no earlier than that frame
    # already shows the change — `settle` says how many pictures later it may
    # first appear.
    mounted = entry["frame"]
    settle = step["settle"]
    try:
        frames = recording.pictures_from(mounted, settle + 1, timeout)
    except Failed as error:
        return [f"{name}: {error}"]
    for path in frames:
        number = int(path.stem.split("-")[1])
        if "still" in step:
            wrong += check_frame(path, step["still"], tolerance, f"{name}, frame {number}, what must not move")
    wrong += check_frame(frames[-1], step["shows"], tolerance, f"{name}, the picture at frame {int(frames[-1].stem.split('-')[1])}, the change")
    return wrong


def body_of(answer: dict, name: str) -> dict | None:
    """The JSON a tool call answered with, or None when there is none.

    Every tool's result is one text content block holding a JSON object; a
    replay step and a digest comparison both read that object.
    """
    result = answer.get("result") or {}
    if result.get("isError"):
        return None
    content = result.get("content") or []
    if not content:
        return None
    try:
        body = json.loads(content[0]["text"])
    except (KeyError, IndexError, json.JSONDecodeError, TypeError):
        return None
    if not isinstance(body, dict) or "digest" not in body:
        return None
    return body


def window_of(scene: Path) -> tuple[int, int]:
    """The window the scene asks for, for sizing the virtual screen."""
    try:
        window = tomllib.loads(scene.read_text(encoding="utf-8")).get("window", {})
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise Unusable(f"cannot read the scene {scene}: {error}") from error
    width, height = window.get("width", 1280), window.get("height", 720)
    if not (isinstance(width, int) and isinstance(height, int) and width > 0 and height > 0):
        raise Unusable(f"{scene}: `window.width` and `window.height` must be positive numbers")
    return width, height


def run(spec: dict, spec_path: Path, out: Path, timeout: int, tolerance: int) -> int:
    scene = (spec_path.parent / spec["scene"]).resolve()
    launch = still.display_command(
        bool(os.environ.get("DISPLAY")),
        shutil.which("xvfb-run"),
        still.has_vulkan_driver(),
        window_of(scene),
    )
    frames = out / "frames"
    command = [
        *launch,
        "cargo",
        "run",
        "--quiet",
        "--offline",
        "--locked",
        "--package",
        "midori-cli",
        "--",
        "run",
        str(scene),
        "--serve-mcp",
        "--capture-dir",
        str(frames),
    ]
    print(f"mcp-session: {shlex.join(command)}", file=sys.stderr)
    started = time.monotonic()
    with open(out / "stderr.log", "wb") as errors, open(out / "transcript.jsonl", "w", encoding="utf-8") as log:
        process = subprocess.Popen(
            command,
            cwd=ROOT,
            # A session of its own: see `end_tree`.
            start_new_session=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=errors,
            text=True,
            encoding="utf-8",
            bufsize=1,
        )
        session = Session(
        spec["era"],
        Lines(process.stdout.fileno()),
        Lines(process.stdin.fileno()),
        log,
        timeout=timeout,
    )
        recording = Recording(frames)
        failures: list[str] = []
        try:
            recording.wait_ready(timeout)
            if spec["era"] == "legacy":
                opened = session.request(
                    "initialize",
                    {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {"elicitation": {"form": {}}},
                        "clientInfo": {"name": "midori-mcp-session", "version": "1"},
                    },
                )
                failures += judge(opened, {"protocolVersion": "2025-06-18"}, "initialize")
            for step in spec["step"]:
                try:
                    wrong = run_step(session, recording, step, timeout, tolerance)
                except Failed as error:
                    wrong = [f"{step['name']}: {error}"]
                failures += wrong
                print(("✗ " if wrong else "✓ ") + step["name"], file=sys.stderr)
                for line in wrong:
                    print(f"    {line}", file=sys.stderr)
        finally:
            # Closing the input is how a client says it is done.
            try:
                os.close(process.stdin.fileno())
            except OSError:
                pass
            try:
                code = process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                code = "killed"
                failures.append("the server did not exit within 30 s of its input closing")
            # Whatever the exit was — clean, hang, killed — the group is ended
            # the same way the other launchers end theirs. On a clean exit this
            # is a no-op (the group is already empty, and signalling a reaped
            # child is nothing); on any other exit it is the difference between
            # a machine that is clean and one that is not. Defensive: the
            # interesting case — a clean exit that *leaves a group member* — is
            # not producible here (the server command is hardcoded), so no test
            # observes this line doing work. Say so rather than count it.
            end_tree(process)
    if code != 0:
        failures.append(f"the server exited with {code}, expected 0")
    count = len(spec["step"])
    seconds = time.monotonic() - started
    print(
        f"mcp-session: {count} steps in {seconds:.1f} s; {len(list(frames.glob('frame-*.png')))} frames recorded",
        file=sys.stderr,
    )
    if failures:
        for line in failures:
            print(f"✗ {line}", file=sys.stderr)
        print(f"mcp-session: {len(failures)} failed", file=sys.stderr)
        return EXIT_FAILED
    print(f"mcp-session: all {count} steps went as the spec says", file=sys.stderr)
    return 0


# ---- the tool's own checks ------------------------------------------------


def selftest() -> int:
    import threading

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

    # A tool's body: the JSON a digest is read out of, and the shapes that are
    # not one.
    digesting = {"result": {"content": [{"text": json.dumps({"digest": "ab", "revision": 3})}]}}
    expect(body_of(digesting, "x") == {"digest": "ab", "revision": 3}, "a tool's body is read")
    for broken, why in (
        ({"result": {"content": [{"text": "not json"}]}}, "not JSON"),
        ({"result": {"content": []}}, "no content"),
        ({"result": {"content": [{"text": json.dumps({"objects": 2})}]}}, "no digest"),
        ({"result": {"isError": True, "content": [{"text": "{}"}]}}, "an error"),
    ):
        expect(body_of(broken, "x") is None, f"an answer with {why} has no body")
    # The three keys the replay steps need are keys a step may say.
    for key in ("replay", "same_digest_as", "digest_changes"):
        expect(key in STEP_KEYS, f"`{key}` is a step key")

    # Reading an answer.
    answer = {"jsonrpc": "2.0", "id": 1, "result": {"resultType": "complete", "isError": False, "content": [{"type": "text", "text": "ok then"}], "structuredContent": {"revision": 2, "objects": [{"id": "a"}, {"id": "b"}]}, "tools": [1, 2, 3]}}
    expect(judge(answer, {"result_type": "complete", "is_error": False, "structuredContent.revision": 2}, "x") == [], "what holds")
    expect(judge(answer, {"tools": 3}, "x") == [], "an integer against a list is its length")
    expect(len(judge(answer, {"tools": 10}, "x")) == 1, "the wrong length")
    expect(len(judge(answer, {"structuredContent.objects.0.id": "a"}, "x")) == 0, "a path into a list")
    expect(len(judge(answer, {"structuredContent.objects.0.id": "z"}, "x")) == 1, "the wrong element")
    expect(len(judge(answer, {"structuredContent.missing": 1}, "x")) == 1, "a missing place")
    expect(judge(answer, {"text_contains": "ok"}, "x") == [] and len(judge(answer, {"text_contains": "no"}, "x")) == 1, "text")
    expect(judge(answer, {"result_type": "input_required"}, "x"), "the wrong resultType")
    errored = {"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "Unknown tool: x"}}
    expect(judge(errored, {"error_code": -32602}, "x") == [], "the expected error")
    expect(len(judge(errored, {"error_code": -32601}, "x")) == 1, "another error")
    expect(len(judge(errored, {}, "x")) == 1, "an error nobody asked for")
    expect(at({"a": {"b": [10, {"c": 5}]}}, "a.b.1.c") == 5 and at({}, "a") is None, "paths")
    # A key that holds dots is still addressable, at any depth.
    dotted = {"_meta": {"io.modelcontextprotocol/serverInfo": {"name": "midori"}}, "a.b": {"c": 1}}
    expect(at(dotted, "_meta.io.modelcontextprotocol/serverInfo.name") == "midori", "a dotted key")
    expect(at(dotted, "a.b.c") == 1, "a dotted key beside a plain one")
    expect(at(dotted, "a") is None, "a prefix that is not a key")
    expect(confirmation("accept") == {"action": "accept", "content": {"confirm": True}} and confirmation("decline") == {"action": "decline"}, "confirmations")

    # The spec.
    with tempfile.TemporaryDirectory(prefix="mcp-session-selftest-") as scratch:
        root = Path(scratch)
        (root / "scene.toml").write_text('schema = 1\nid = "s"\n[[nodes]]\nid = "n"\nkind = "ui.node"\n', encoding="utf-8")
        good = '''
scene = "scene.toml"
era = "modern"

[[step]]
name = "list"
method = "tools/list"
[step.expect]
tools = 10

[[step]]
name = "move"
method = "tools/call"
settle = 1
[step.params]
name = "object.update"
[step.expect]
"structuredContent.revision" = 2
[step.shows]
[[step.shows.counts]]
name = "the cube"
color = "#3fb950"
at_least = 8000
[[step.still.counts]]
name = "the other cube"
color = "#f78166"
at_least = 8000
'''
        spec = root / "good.session.toml"
        spec.write_text(good, encoding="utf-8")
        loaded = load_session(spec)
        expect(loaded["era"] == "modern" and len(loaded["step"]) == 2, "a spec loads")
        expect(loaded["step"][0]["settle"] == 0 and loaded["step"][1]["settle"] == 1, "settle defaults to zero")
        expect("counts" in loaded["step"][1]["shows"], "a picture is read as a still spec")
        for broken, what in [
            ('scene = "missing.toml"\n[[step]]\nname = "x"\nmethod = "ping"\n', "no scene"),
            ('[[step]]\nname = "x"\nmethod = "ping"\n', "`scene`"),
            ('scene = "scene.toml"\n', "no `[[step]]`"),
            ('scene = "scene.toml"\n[[step]]\nmethod = "ping"\n', "`name`"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\n', "`method`"),
            ('scene = "scene.toml"\nflavour = "modern"\n[[step]]\nname = "x"\nmethod = "ping"\n', "not something a session spec"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "ping"\nwhy = "?"\n', "not something a step can say"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "ping"\nsettle = -1\n', "`settle`"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "tools/call"\n[step.confirm]\nanswer = "perhaps"\n', "`confirm`"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "tools/call"\n[step.confirm]\nanswer = "accept"\n', "input_required"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "ping"\nno_change = true\n[step.shows]\nsize = [4, 4]\n', "disagree"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "ping"\n[step.shows]\nsize = [4, 4]\n', "states no expectation"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "ping"\n[step.shows]\n[[step.shows.counts]]\nname = "c"\ncolor = "#ff0000"\nat_least = 5\nat_most = 3\n', "below `at_least`"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "ping"\n[step.still]\n[[step.still.counts]]\nname = "c"\ncolor = "#ff0000"\nat_least = 5\n', "`still` without `shows`"),
            ('scene = "scene.toml"\n[[step]]\nname = "x"\nmethod = "ping"\n[step.shows]\n[[step.shows.counts]]\nname = "c"\ncolor = "#ff0000"\nat_least = 5\nsettle = 1\n', "before its `[step.…]` tables"),
        ]:
            path = root / "broken.session.toml"
            path.write_text(broken, encoding="utf-8")
            refuses(lambda path=path: load_session(path), what)

        # The client, against a server of this test's own.
        def serve(era: str, asked: list) -> None:
            """Answers the client's lines, until they stop coming."""
            while True:
                line = server_in.readline(120)
                if not line:
                    return
                message = json.loads(line)
                method = message.get("method")
                if method == "initialize":
                    server_out.writeline(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": {"protocolVersion": message["params"]["protocolVersion"], "capabilities": {}, "serverInfo": {"name": "fake", "version": "0"}}}))
                elif method == "ping":
                    server_out.writeline(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": {}}))
                elif method == "notifications/sent-by-the-client":
                    # Nothing comes back for a notification, and the server
                    # notes that it arrived.
                    asked.append(("notified", message.get("method")))
                    continue
                elif method == "tools/call" and message["params"]["name"] == "object.destroy" and "inputResponses" in message["params"]:
                    # The retry: the user's answer decides, as the real
                    # server decides it.
                    asked.append(("retried", message["params"]))
                    accepted = message["params"]["inputResponses"]["confirm"]["action"] == "accept"
                    server_out.writeline(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": {"resultType": "complete", "isError": not accepted, "content": []}}))
                elif method == "tools/call" and message["params"]["name"] == "object.destroy" and "confirm_token" not in message["params"].get("arguments", {}):
                    if era == "modern":
                        server_out.writeline(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": {"resultType": "input_required", "inputRequests": {"confirm": {"method": "elicitation/create", "params": {}}}, "requestState": "tok"}}))
                    else:
                        asked.append(("asked", message["params"]))
                        server_out.writeline(json.dumps({"jsonrpc": "2.0", "id": "q1", "method": "elicitation/create", "params": {}}))
                        # The answer to q1 arrives as the next line.
                        answer = json.loads(server_in.readline(120))
                        server_out.writeline(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": {"isError": answer["result"]["action"] != "accept", "content": []}}))
                else:
                    # A notification first, then the answer: a client must
                    # skip what is not the answer it is waiting for.
                    server_out.writeline(json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}}))
                    server_out.writeline(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": {"structuredContent": message["params"], "tools": [1, 2, 3]}}))

        for era in ("modern", "legacy"):
            # Two pipes: the requests go one way, the answers the other.
            requests_read, requests_write = os.pipe()
            answers_read, answers_write = os.pipe()
            server_in = Lines(requests_read)
            server_out = Lines(answers_write)
            asked: list = []
            thread = threading.Thread(target=serve, args=(era, asked), daemon=True)
            thread.start()
            session = Session(
                era,
                Lines(answers_read),
                Lines(requests_write),
                open(os.devnull, "w"),
                timeout=60,
            )
            if era == "modern":
                seen = session.request("tools/list", {})["result"]["structuredContent"]
                expect(seen["_meta"][VERSION_KEY] == PROTOCOL and CAPABILITIES_KEY in seen["_meta"], "the modern request carries its `_meta`")
                # The notification the server put in front of its answer was
                # skipped, and is remembered.
                expect(any(message.get("method") == "notifications/progress" for message in session.seen), f"{era}: the server's notification arrived")
            else:
                seen = session.request("ping")["result"]
                expect(seen == {}, "the old ping")
            session.notify("notifications/sent-by-the-client", {"x": 1})
            # A question, answered.
            step = {"name": "remove", "method": "tools/call", "params": {"name": "object.destroy", "arguments": {"id": "x"}}, "expect": {"result_type": "input_required"} if era == "modern" else {}, "confirm": {"answer": "accept", "expect": {"is_error": False}}}
            recording = Recording(root / "none")
            wrong = run_step(session, recording, step, 5, 6)
            expect(wrong == [], f"{era}: a confirmed removal goes through: {wrong}")
            retried = [params for kind, params in asked if kind == "retried"]
            if era == "modern":
                # The retry carries the user's answer *and* the confirmation
                # the question was issued with, which is what binds one to
                # the other.
                expect(len(retried) == 1, f"{era}: one retry, got {len(retried)}")
                expect(retried[0]["inputResponses"]["confirm"] == {"action": "accept", "content": {"confirm": True}}, f"{era}: the answer went back whole: {retried[0]}")
                expect(retried[0].get("requestState") == "tok", f"{era}: the confirmation it was issued with: {retried[0]}")
            else:
                # The older semantics: the server asked, the client answered,
                # and the call went through without a second request.
                expect(
                    any(kind == "asked" for kind, _ in asked),
                    f"{era}: the server asked before removing: {asked}",
                )
                expect(not retried, f"{era}: nothing is retried on these semantics")
                # The notification is written before the call, but the fake
                # server appends it in another thread: give it a moment rather
                # than racing it. (It passed alone and failed once in the gate
                # under load — a timing assumption, not a defect.)
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline and not any(
                    kind == "notified" for kind, _ in asked
                ):
                    time.sleep(0.01)
                expect(
                    any(kind == "notified" for kind, _ in asked),
                    f"{era}: the notification arrived",
                )
            # Declined.
            step["confirm"] = {"answer": "decline", "expect": {"is_error": True}}
            wrong = run_step(session, recording, step, 5, 6)
            expect(wrong == [], f"{era}: a declined removal is an error result: {wrong}")
            declined = [params for kind, params in asked if kind == "retried"]
            if era == "modern":
                expect(declined[-1]["inputResponses"]["confirm"]["action"] == "decline", f"{era}: the decline went back: {declined[-1]}")
            # The stream is the protocol.
            broken_read, broken_write = os.pipe()
            os.write(broken_write, b"not json\n")
            os.close(broken_write)
            broken = Session(
                "modern",
                Lines(broken_read),
                Lines(os.open(os.devnull, os.O_WRONLY)),
                open(os.devnull, "w"),
                timeout=60,
            )
            try:
                broken.request("tools/list")
                raise AssertionError("a line that is not a message must fail")
            except Failed as error:
                expect("not a message" in str(error), str(error))

        # The recording, as it appears.
        frames = root / "frames"
        frames.mkdir()
        recording = Recording(frames)
        expect(recording.edits() == [], "no log yet")
        try:
            recording.wait_edit(1, 0.1)
            raise AssertionError("an edit that never comes must fail")
        except Failed as error:
            expect("did not happen" in str(error), str(error))

        def appear() -> None:
            time.sleep(0.05)
            (frames / "ready").write_text("7\n", encoding="utf-8")
            (frames / "edits.jsonl").write_text('{"edit": 1, "frame": 9}\n', encoding="utf-8")
            (frames / "frame-00000009.png").write_bytes(b"x")

        threading.Thread(target=appear, daemon=True).start()
        expect(recording.wait_ready(5) == 7, "the marker names the frame")
        expect(recording.wait_edit(1, 5)["frame"] == 9, "the edit names its frame")
        expect(recording.wait_frame(9, 5).name == "frame-00000009.png", "the frame arrives")
        # A frame is checked by the still checker.
        from PIL import Image

        Image.new("RGB", (4, 2), (0x3F, 0xB9, 0x50)).save(frames / "frame-00000010.png")
        wrong = check_frame(frames / "frame-00000010.png", {"counts": [{"name": "green", "color": "#3fb950", "at_least": 8}]}, 6, "f10")
        expect(wrong == [], f"a frame that shows it: {wrong}")
        wrong = check_frame(frames / "frame-00000010.png", {"counts": [{"name": "green", "color": "#3fb950", "at_least": 9}]}, 6, "f10")
        expect(len(wrong) == 1 and "8 pixels" in wrong[0], wrong)
        wrong = check_frame(frames / "frame-00000011.png", {"counts": [{"name": "green", "color": "#3fb950", "at_least": 1}]}, 6, "f11")
        expect(len(wrong) == 1, "a frame that is not there")

    # The torn-tail tolerance: `edits.jsonl` is written by the binary while
    # this tool polls it, so the LAST line can be torn mid-write — tolerated
    # (the next poll reads a complete file); a tear anywhere else is a defect
    # and raises. (A delta review measured this shape crashing a lane that
    # reads a lane's output; reload.py had the same hole.)
    with tempfile.TemporaryDirectory(prefix="mcp-session-entries-") as scratch:
        frames = Path(scratch)

        def write_entries(lines: list[str]) -> None:
            (frames / "edits.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")

        write_entries(['{"frame": 1}', '{"frame": 2}'])
        recording = Recording.__new__(Recording)
        recording.frames = frames
        expect(len(recording.edits()) == 2, "a whole file reads whole")
        write_entries(['{"frame": 1}', '{"frame": 2}', '{"frame": 3'])
        expect(len(recording.edits()) == 2, "a torn trailing line is tolerated")
        write_entries(['{"frame": 1}', '{"frame": 2}', '{"frame": 3}'])
        expect(len(recording.edits()) == 3, "a whole file with a trailing newline reads whole")
        write_entries(['{"frame": 1}', 'not json', '{"frame": 3}'])
        raised = False
        try:
            recording.edits()
        except json.JSONDecodeError:
            raised = True
        expect(raised, "a tear in the middle is a defect, not noise")
        # The reader's copy of the raw-codepoint contract: a record whose JSON
        # string value carries a raw U+2028 is data, not a line break —
        # splitlines would tear it (reload.py's reader is pinned the same way
        # for its own copy). This file's records are numeric + hex today, so
        # the shape is not producible from the writer; the pin guards the
        # reader against a refactor that changes that.
        write_entries(['{"frame": 1, "note": "line\u2028separator"}'])
        expect(len(recording.edits()) == 1, "a raw U+2028 inside a string is data")

    class _NoRecording:
        """A `Recording` stand-in: a replay step reads no frames."""

        def edits(self) -> list[dict]:
            return []

        def pictures(self) -> list[int]:
            return []

    # The replay step's constancy check — M0's second acceptance line over the
    # wire. It has no pin of its own until now: disabling the `len(seen) != 1`
    # comparison left the whole selftest green (measured), so the single most
    # important assertion of the lane was unguarded.
    class FakeSession:
        """Answers `scene.describe` with whatever digest it is told to."""

        def __init__(self, digests: list[tuple[str, int]]) -> None:
            self.script = list(digests)
            self.next_id = 0
            self.digests: dict[str, str] = {}
            self.on_server_request = None

        def request(self, method: str, params: dict | None = None) -> dict:
            digest, revision = self.script.pop(0) if self.script else ("d" * 64, 1)
            body = json.dumps({"digest": digest, "revision": revision})
            return {"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": body}]}}

    steady = [("a" * 64, 7)] * 100
    fake = FakeSession(steady)
    wrong = run_step(fake, _NoRecording(), {"name": "reads", "method": "tools/call", "replay": 100, "expect": {"is_error": False}}, 1.0, 0)
    expect(wrong == [], f"a hundred identical reads pass: {wrong}")
    expect(fake.digests.get("reads") == "a" * 64, "the steady digest is recorded for later steps")

    drifting = [("a" * 64, 7)] * 99 + [("b" * 64, 7)]
    wrong = run_step(FakeSession(drifting), _NoRecording(), {"name": "reads", "method": "tools/call", "replay": 100, "expect": {"is_error": False}}, 1.0, 0)
    expect(bool(wrong) and "different (digest, revision) pairs" in wrong[0], f"a read that drifts is caught: {wrong}")

    # The `no_change` step's "no revision" check — M0's first acceptance line
    # ("a refused write must not produce a revision"). It only fires when the
    # binary is WRONG, so no happy-path lane can pin it: disabling it left the
    # selftest green (measured). A fake recording that reports an extra edit
    # pins the direction.
    class _EditedAnyway:
        """A recording that says the window took a revision it should not have."""

        def __init__(self) -> None:
            self.pictures_taken = 0
            self.edits_seen: list[dict] = []

        def pictures(self) -> list[int]:
            return list(range(self.pictures_taken))

        def wait(self, predicate, what: str, timeout: float) -> None:
            # Hand the caller the two extra pictures it asks for, and — this is
            # the point — a revision it should never have taken.
            self.pictures_taken += 2
            self.edits_seen.append({"revision": 2, "frame": 9})
            if not predicate():
                raise Failed(f"the test's own fake refused: {what}")

        def edits(self) -> list[dict]:
            return self.edits_seen

    fake = _EditedAnyway()
    fake.edits_seen = [{"revision": 1, "frame": 1}]  # `before` is read as 1
    wrong = run_step(
        FakeSession([]),
        fake,
        {"name": "a refused write", "method": "tools/call", "no_change": True},
        1.0,
        0,
    )
    expect(
        any("brought to revision" in line for line in wrong),
        f"an edit that arrives despite `no_change` is reported: {wrong}",
    )

    # Two more failure-only checks with no pin (measured: both mutations left
    # the selftest green). Each can only fire when the binary misbehaves, so the
    # fakes have to misbehave on purpose.
    #
    # (a) `digest_changes`: a write that leaves the digest where it was.
    stationary = FakeSession([("a" * 64, 3), ("a" * 64, 3)])
    wrong = run_step(
        stationary,
        _NoRecording(),
        # A replay of one records the digest for the next step, which is the
        # only way `digest_changes` has something to compare against.
        {"name": "first read", "method": "tools/call", "replay": 1, "expect": {"is_error": False}},
        1.0,
        0,
    )
    expect(wrong == [], f"the setup read passes: {wrong}")
    wrong = run_step(
        stationary,
        _NoRecording(),
        {"name": "a write", "method": "tools/call", "digest_changes": "first read", "expect": {"is_error": False}},
        1.0,
        0,
    )
    expect(
        any("nothing changed" in line for line in wrong),
        f"a write that changes nothing is reported: {wrong}",
    )

    # (b) the confirmation: a server that acts without asking first.
    class _NeverAsks(FakeSession):
        era = "legacy"

    wrong = run_step(
        _NeverAsks([("b" * 64, 1)]),
        _NoRecording(),
        {
            "name": "a confirmed write",
            "method": "tools/call",
            "confirm": {"answer": "yes", "expect": {"is_error": False}},
            "expect": {"is_error": False},
        },
        1.0,
        0,
    )
    expect(
        any("did not ask" in line for line in wrong),
        f"a server that acts without asking is reported: {wrong}",
    )

    print(f"mcp-session selftest: {checks} assertions passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("session", type=Path, nargs="?", help="the session spec to drive")
    parser.add_argument("--out", type=Path, help="where the frames, the transcript and the server's log go")
    parser.add_argument("--timeout", type=int, default=120, help="seconds to wait for any one thing")
    parser.add_argument("--tolerance", type=int, default=6, help="per-channel colour tolerance, as for a still")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic, then exit")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.session is None:
        parser.error("a session spec is required (or --selftest)")
    if args.timeout < 1 or not 0 <= args.tolerance <= 255:
        parser.error("--timeout must be ≥ 1 and --tolerance in 0..255")

    try:
        spec = load_session(args.session)
        if not spec["scene"] or not (args.session.parent / spec["scene"]).is_file():
            raise still.Prerequisite(f"no scene at {spec['scene']}")
        window_of((args.session.parent / spec["scene"]).resolve())
        # A display to show the window in, or Xvfb and a Vulkan driver.
        still.display_command(
            bool(os.environ.get("DISPLAY")), shutil.which("xvfb-run"), still.has_vulkan_driver(), (1, 1)
        )
        out = args.out or (
            Path(os.environ.get("CARGO_TARGET_DIR") or (ROOT / "target")) / "sessions" / args.session.stem
        )
        if out.exists():
            shutil.rmtree(out)
        out.mkdir(parents=True)
    except Unusable as error:
        print(f"mcp-session: {error}", file=sys.stderr)
        return EXIT_UNUSABLE
    except (still.Prerequisite, OSError) as error:
        print(f"mcp-session: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE

    try:
        return run(spec, args.session, out, args.timeout, args.tolerance)
    except Failed as error:
        print(f"mcp-session: {error}", file=sys.stderr)
        return EXIT_FAILED
    except OSError as error:
        print(f"mcp-session: {error}", file=sys.stderr)
        return EXIT_PREREQUISITE


if __name__ == "__main__":
    raise SystemExit(main())
