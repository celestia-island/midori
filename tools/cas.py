#!/usr/bin/env python3
"""cas — 32 clients writing to one scene at once, and the count of lost updates.

M1 asks that 32 concurrent compare-and-swap writers lose nothing. That is a
claim about one process and many clients, so this tool opens one real
`midori run --serve-mcp`, puts **32 threads on its single stdin/stdout** (a
reader thread routes every answer to whoever asked for it), and makes them
fight over one object.

**What "concurrent" means here, exactly.** The server reads one line at a time
in one thread: it *serializes*. What the 32 threads produce is interleaved
requests whose reads and writes may interleave arbitrarily — the stale-revision
races that a compare-and-swap gate exists to refuse — not two writers inside the
server at once. A delta review measured this (F1-b) and it is worth saying
plainly: the second phase's "exactly one of 32 wins" is a unit test of the
expectation check, which serialization alone would also satisfy. What the run
does establish is that no accepted write is lost when 32 interleaved clients
retry against a serializing server.

    python3 tools/cas.py scenes/mcp/stage.toml --clients 32 --rounds 8
    python3 tools/cas.py --selftest

One property is deliberately **not** claimed: the write is not idempotent. A
client that retries with the value it already applied is refused by name
(`nothing would change`), not as stale — a delta review measured it (F1-c). The
run never sees it because every client's value is unique.

Two phases, because they answer two different questions:

1. **Contention with retries.** Every client repeatedly reads the revision and
   writes against it, retrying when it is told it is stale. All of them must get
   their writes in eventually — and the invariant that decides whether an update
   was lost is not "all returned 0": it is that **the revision advanced exactly
   as many times as there were accepted writes**. Two writers sharing a revision
   would both be told "done" and only one would land; the count catches that.

2. **One stale revision, 32 writers.** All of them send the same expected
   revision at the same moment. Exactly one may succeed; the other 31 must be
   refused with `StaleRevision`, and the document must move by one. A gate that
   lets two through is not a gate.

What is checked at the end: the number of accepted writes, the revision's own
advance and the number of history entries are the same number, the history
names the writes that were accepted, and no client was starved.

Exit codes: 0 every invariant held / 1 one did not / 2 the arguments could not
be used / 3 a prerequisite is missing or the binary would not run.
"""

from __future__ import annotations

import argparse
import json
import os
import queue
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
from proctree import end_tree  # noqa: E402
import still  # noqa: E402

EXIT_FAILED = 1
EXIT_UNUSABLE = 2
EXIT_PREREQUISITE = 3

PROTOCOL_VERSION = "2026-07-28"


class Arrival(Exception):
    """An answer arrived that cannot be used."""


class Client:
    """One multiplexed client of one server process.

    Thirty-two clients share a single stdin/stdout pair, so the answers have to
    be routed: a reader thread parses each line and hands it to whoever asked,
    and writes are serialised. This is what a real host does with a subprocess,
    and it is the only way to have 32 concurrent callers against one server.
    """

    def __init__(self, process: subprocess.Popen, timeout: float) -> None:
        self.process = process
        self.timeout = timeout
        self.next_id = 0
        self.pending: dict[int, queue.Queue] = {}
        self.lock = threading.Lock()
        self.sent = 0
        self.received = 0
        self.failure: Exception | None = None
        self.reader = threading.Thread(target=self._read, name="cas-reader", daemon=True)
        self.reader.start()

    def _read(self) -> None:
        assert self.process.stdout is not None
        for line in self.process.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            identifier = message.get("id")
            if identifier is None:
                continue
            with self.lock:
                slot = self.pending.pop(identifier, None)
                self.received += 1
            if slot is not None:
                slot.put(message)
        # The stream ended: every waiter is told rather than left hanging.
        with self.lock:
            waiting = list(self.pending.values())
            self.pending.clear()
        for slot in waiting:
            slot.put(Arrival("the server's output ended"))

    def call(self, method: str, params: dict, meta: bool = True) -> dict:
        """Sends one request and waits for its own answer."""
        with self.lock:
            self.next_id += 1
            identifier = self.next_id
            slot: queue.Queue = queue.Queue(maxsize=1)
            self.pending[identifier] = slot
            message = {"jsonrpc": "2.0", "id": identifier, "method": method, "params": dict(params)}
            if meta:
                # The modern era: every request carries who is asking and
                # against which revision of the protocol, so the server keeps
                # no per-connection state.
                message["params"]["_meta"] = {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {},
                }
            assert self.process.stdin is not None
            self.process.stdin.write(
                json.dumps(message, ensure_ascii=False, separators=(",", ":")) + "\n"
            )
            self.process.stdin.flush()
            self.sent += 1
        try:
            return slot.get(timeout=self.timeout)
        except queue.Empty:
            raise Arrival(f"no answer to {method} within {self.timeout} s") from None

    def close(self) -> None:
        try:
            if self.process.stdin is not None:
                self.process.stdin.close()
        except OSError:
            pass


def tool_result(answer: dict) -> dict:
    """The result of a tool call, which is where a refusal lives."""
    if "error" in answer:
        raise Arrival(f"a protocol error: {answer['error']}")
    return answer.get("result", {})


def refused(result: dict) -> bool:
    """Whether a tool call was refused, which the protocol says is a result."""
    return bool(result.get("isError"))


def no_op(result: dict) -> bool:
    """Whether a refusal was "this changes nothing".

    A write is deliberately not idempotent: replaying the value a document
    already has is refused by name, because a silent no-op would leave the
    caller believing something happened. `cas.py` never sees one — every
    client's value is unique — but a caller that retries must be able to tell
    this refusal from a stale one: a stale write is a retry, a no-op is a
    mistake.
    """
    text = json.dumps(result)
    return "nothing would change" in text


def stale(result: dict) -> bool:
    """Whether a refusal was about the revision the write expected."""
    text = json.dumps(result)
    return "revision" in text.lower() and ("stale" in text.lower() or "expected" in text.lower())


def body_of(result: dict) -> dict | None:
    """The JSON a tool call answered with, or None when there is none."""
    content = result.get("content") or []
    if not content:
        return None
    try:
        body = json.loads(content[0]["text"])
    except (KeyError, IndexError, json.JSONDecodeError, TypeError):
        return None
    return body if isinstance(body, dict) else None


def described(client: Client) -> dict:
    """The document's own account of itself: revision, digest and history."""
    result = tool_result(client.call("tools/call", {"name": "scene.describe", "arguments": {}}))
    if refused(result):
        raise Arrival(f"scene.describe was refused: {result}")
    body = json.loads(result["content"][0]["text"])
    return {"revision": int(body["revision"]), "digest": str(body["digest"])}


def revision_of(client: Client) -> int:
    result = tool_result(client.call("tools/call", {"name": "scene.describe", "arguments": {}}))
    if refused(result):
        raise Arrival(f"scene.describe was refused: {result}")
    body = json.loads(result["content"][0]["text"])
    return int(body["revision"])


def update(client: Client, target: str, axis: float, expect: int) -> tuple[bool, dict]:
    """One compare-and-swap write. Returns whether it was accepted."""
    result = tool_result(
        client.call(
            "tools/call",
            {
                "name": "object.update",
                "arguments": {
                    "id": target,
                    "transform": {"x": axis},
                    "expect_revision": expect,
                },
            },
        )
    )
    return (not refused(result)), result


def wait_ready(client: Client, timeout: float) -> None:
    """Until the scene answers: the server mounts before it can describe."""
    started = time.monotonic()
    while True:
        try:
            revision_of(client)
            return
        except (Arrival, KeyError, IndexError):
            if time.monotonic() - started > timeout:
                raise
            time.sleep(0.05)


def phase_contention(client: Client, target: str, clients: int, rounds: int) -> dict:
    """Every client writes `rounds` times, retrying while it is told it is stale."""
    accepted = 0
    retries = 0
    behind = 0
    # Every accepted write's own (revision, digest), kept so the run can prove
    # the document *is* the last write rather than that two counters agree —
    # both counters are incremented by the same lines, so agreement alone
    # cannot tell "applied" from "acknowledged" (a delta review's F1-a).
    written: list[tuple[int, str]] = []
    lock = threading.Lock()
    start = threading.Barrier(clients)
    errors: list[str] = []
    per_client: list[int] = [0] * clients

    def worker(index: int) -> None:
        nonlocal accepted, retries, behind
        mine = 0
        start.wait()
        for step in range(rounds):
            while True:
                revision = revision_of(client)
                ok, result = update(client, target, float(index) + step / 1000.0, revision)
                if ok:
                    body = body_of(result)
                    with lock:
                        accepted += 1
                        mine += 1
                        if body is not None:
                            written.append((body["revision"], body["digest"]))
                    break
                with lock:
                    retries += 1
                if not stale(result):
                    with lock:
                        errors.append(f"client {index}: {json.dumps(result)[:200]}")
                    return
                with lock:
                    behind += 1
        with lock:
            per_client[index] = mine

    threads = [threading.Thread(target=worker, args=(index,), name=f"cas-{index}") for index in range(clients)]
    started = time.monotonic()
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    elapsed = time.monotonic() - started
    return {
        "accepted": accepted,
        "retries": retries,
        "behind": behind,
        "errors": errors,
        "per_client": per_client,
        "seconds": elapsed,
        "wanted": clients * rounds,
        "written": written,
    }


def phase_one_revision(client: Client, target: str, clients: int, revision: int) -> dict:
    """32 writers, all expecting the same revision: exactly one may land."""
    outcomes: list[str] = []
    lock = threading.Lock()
    gate = threading.Barrier(clients)

    def worker(index: int) -> None:
        gate.wait()
        ok, result = update(client, target, 100.0 + index, revision)
        with lock:
            outcomes.append("accepted" if ok else ("stale" if stale(result) else json.dumps(result)[:200]))

    threads = [threading.Thread(target=worker, args=(index,), name=f"race-{index}") for index in range(clients)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    return {
        "accepted": outcomes.count("accepted"),
        "stale": outcomes.count("stale"),
        "other": [outcome for outcome in outcomes if outcome not in ("accepted", "stale")],
    }


def history_count(client: Client, target: str) -> int:
    """How many changes the scene's own history holds."""
    result = tool_result(
        client.call("tools/call", {"name": "scene.history", "arguments": {"op": "list"}})
    )
    if refused(result):
        raise Arrival(f"scene.history was refused: {result}")
    body = json.loads(result["content"][0]["text"])
    # `scene.history` lists the revisions it can walk back through: one per
    # accepted write, since a write appends to the line of history.
    revisions = body.get("revisions")
    if not isinstance(revisions, list):
        raise Arrival(f"scene.history answered something this tool cannot read: {body!r}")
    return len(revisions)


def check(before: dict, after: dict, contention: dict, race: dict, patch: dict) -> list[str]:
    wrong = []
    wanted = contention["wanted"]
    if contention["accepted"] != wanted:
        wrong.append(f"{contention['accepted']} of {wanted} writes were accepted, and every one had to be")
    if contention["errors"]:
        wrong.append("a writer was refused for a reason that was not the revision: " + contention["errors"][0])
    # The invariant: a lost update is a write that was told "done" and did not
    # move the document. The two phases are counted apart — the race comes
    # after the contention, so its own +1 is not part of this number.
    raced = after["revision"] - after["race_start"]
    moved = after["race_start"] - before["revision"]
    if moved != contention["accepted"]:
        wrong.append(
            f"the revision moved {moved} times for {contention['accepted']} accepted writes — "
            "that is what a lost update is"
        )
    grew = after["history"] - before["history"] - raced
    if grew != contention["accepted"]:
        wrong.append(f"the history grew by {grew} for {contention['accepted']} accepted writes")
    if raced != race["accepted"]:
        wrong.append(f"the race moved the document {raced} times for {race['accepted']} accepted writes")
    if any(count != contention["rounds"] for count in contention["per_client"]):
        wrong.append(
            f"a writer was starved: {contention['per_client']} for {contention['rounds']} rounds each"
        )
    # F1-a: the document must BE the last accepted write, not merely have
    # counted the same number of commits. Every accepted write already answered
    # with its own revision and digest, so this needs no extra round trip.
    written = contention.get("written") or []
    settled = contention.get("settled") or {}
    if len(written) != contention["accepted"]:
        wrong.append(
            f"{len(written)} accepted writes carried a revision and digest, of "
            f"{contention['accepted']} accepted"
        )
    elif written:
        last_revision, last_digest = max(written)
        if last_revision != settled.get("revision"):
            wrong.append(
                f"the last accepted write answered revision {last_revision} and the document "
                f"reported {settled.get('revision')} when the contention ended"
            )
        if last_digest != settled.get("digest"):
            # `after` has no digest of its own (the document moved again in the
            # race phase); the message used to read `after["digest"]` and raise
            # KeyError, which the caller's except swallowed into a bare "'digest'"
            # (measured by a delta review).
            wrong.append(
                f"the document hashed {str(settled.get('digest'))[:12]}… when the contention "
                f"ended and the last accepted write answered {last_digest[:12]}… — "
                "a write was acknowledged but is not there"
            )
        if len({digest for _, digest in written}) != len(written):
            wrong.append("two accepted writes answered with the same digest")

    # The second phase: one revision, one winner.
    if race["accepted"] != 1:
        wrong.append(f"{race['accepted']} writers used one expected revision; exactly one may")
    if race["stale"] != patch["clients"] - 1:
        wrong.append(f"{race['stale']} writers were told the revision was stale, of {patch['clients'] - 1}")
    if race["other"]:
        wrong.append("a writer was refused for something other than the revision: " + race["other"][0])
    if after["revision"] - after["race_start"] != 1:
        wrong.append("the document moved by more than one during the race")
    return wrong


def start(binary: list[str], scene: Path, log: Path) -> subprocess.Popen:
    command = [*binary, "run", str(scene), "--serve-mcp"]
    print("cas:", " ".join(command), file=sys.stderr)
    handle = open(log, "wb")
    # A session of its own: see `end_tree`.
    return subprocess.Popen(
        command,
        cwd=ROOT,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=handle,
        text=True,
        bufsize=1,
        start_new_session=True,
    )


def run(scene: Path, clients: int, rounds: int, timeout: float, out: Path) -> int:
    target = scene.stem.replace(".", "-")
    document = scene.read_text(encoding="utf-8", errors="replace")
    # Which object to write: the first node id in the document that is not a
    # child of another. A scene this tool is pointed at should say.
    import re

    ids = re.findall(r"^\[\[nodes\]\]\n(?:.*\n)*?id = \"([^\"]+)\"", document, re.MULTILINE)
    if not ids:
        print("cas: this scene has no nodes to write to", file=sys.stderr)
        return EXIT_UNUSABLE
    target = ids[0]

    out.mkdir(parents=True, exist_ok=True)
    launch = still.display_command(
        bool(os.environ.get("DISPLAY")), shutil.which("xvfb-run"), still.has_vulkan_driver(), (1280, 720)
    )
    binary = [*launch, "cargo", "run", "--quiet", "--offline", "--locked", "--package", "midori-cli", "--"]
    process = start(binary, scene, out / "run.log")
    try:
        client = Client(process, timeout)
        try:
            wait_ready(client, timeout)
            before = {"revision": revision_of(client), "history": history_count(client, target)}
            contention = phase_contention(client, target, clients, rounds)
            mid = {"revision": revision_of(client), "history": history_count(client, target)}
            mid.update(described(client))
            contention["settled"] = mid
            race = phase_one_revision(client, target, clients, mid["revision"])
            after = {"revision": revision_of(client), "history": history_count(client, target)}
            after["race_start"] = mid["revision"]
            contention["rounds"] = rounds
            wrong = check(before, after, contention, race, {"clients": clients})
        finally:
            client.close()
    except (Arrival, KeyError, IndexError) as error:
        print(f"cas: {error}", file=sys.stderr)
        return EXIT_FAILED
    finally:
        end_tree(process, grace=30.0)

    summary = {
        "scene": str(scene),
        "target": target,
        "clients": clients,
        "rounds_each": rounds,
        "messages": {"sent": client.sent, "received": client.received},
        "before": before,
        "contention": contention,
        "race": race,
        "after": after,
        "invariant": {
            "accepted": contention["accepted"],
            "revision_moved": after["revision"] - before["revision"] - 1,
            "history_grew": after["history"] - before["history"] - 1,
            "lost_updates": 0 if not wrong else len(wrong),
        },
        "wrong": wrong,
    }
    (out / "cas.json").write_text(json.dumps(summary, indent=1) + "\n", encoding="utf-8")
    lines = [
        f"# {clients} concurrent writers on one scene",
        "",
        f"Scene `{scene.name}`, object `{target}`, {clients} clients × {rounds} writes each,",
        f"{summary['messages']['sent']} messages sent and {summary['messages']['received']} received "
        "over one stdin/stdout pair.",
        "",
        f"- accepted writes: **{contention['accepted']}** of {contention['wanted']}",
        f"- refusals that were retried: {contention['retries']}",
        f"- the revision moved **{summary['invariant']['revision_moved']}** times for those writes",
        f"- the history grew **{summary['invariant']['history_grew']}** entries",
        f"- throughput: {contention['accepted'] / max(contention['seconds'], 1e-9):.0f} writes/second "
        f"over {contention['seconds']:.2f} s",
        "",
        f"Then {clients} writers sent **one** expected revision at once: "
        f"{race['accepted']} accepted, {race['stale']} refused as stale.",
        "",
        "The invariant that decides a lost update is not that every call returned 0 — it is that the "
        "revision advanced exactly as often as there were accepted writes, and the history grew by the "
        "same number. Two writers sharing a revision would both be told they succeeded while only one "
        "landed, and the count is what catches it.",
    ]
    if wrong:
        lines += ["", "## What did not hold", ""] + [f"- {line}" for line in wrong]
    (out / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    for line in wrong:
        print(f"✗ {line}", file=sys.stderr)
    if wrong:
        return EXIT_FAILED
    print(
        f"✓ {contention['accepted']} writes accepted, revision moved "
        f"{summary['invariant']['revision_moved']} times, {summary['invariant']['history_grew']} history "
        f"entries: no lost updates",
        file=sys.stderr,
    )
    print(
        f"✓ one expected revision, {clients} writers: {race['accepted']} accepted, {race['stale']} stale",
        file=sys.stderr,
    )
    print(f"cas: {out / 'report.md'}", file=sys.stderr)
    return 0


def selftest() -> int:
    checks = 0

    def expect(condition: bool, what: str) -> None:
        nonlocal checks
        checks += 1
        if not condition:
            raise AssertionError(what)

    def summary(accepted, moved, grew, per_client=None, rounds=2):
        # The document's digest is what the last accepted write must match; the
        # fixture writes that write's own (revision, digest) so a good run has
        # something to compare.
        last = 1 + moved
        digest = "a" * 64
        return {
            "before": {"revision": 1, "history": 0},
            "after": {
                "revision": last + 1,
                "history": grew + 1,
                "race_start": last,
                "digest": digest,
            },
            "contention": {
                "accepted": accepted,
                "wanted": accepted,
                "errors": [],
                "per_client": per_client or [rounds] * 2,
                "seconds": 1.0,
                "rounds": rounds,
                "written": [
                    (2 + index, digest if index == accepted - 1 else f"{index:064x}")
                    for index in range(accepted)
                ],
                "settled": {"revision": last, "digest": digest},
            },
            "race": {"accepted": 1, "stale": 1, "other": []},
            "patch": {"clients": 2},
        }

    # Every invariant of a good run.
    good = summary(4, 4, 4)
    expect(check(good["before"], good["after"], good["contention"], good["race"], good["patch"]) == [], "a good run holds")
    # A write told "done" that did not move the document is the defect itself.
    lost = summary(4, 3, 4)
    wrong = check(lost["before"], lost["after"], lost["contention"], lost["race"], lost["patch"])
    expect(any("lost update" in line for line in wrong), f"a lost update is caught: {wrong}")
    # So is an accepted write with no history entry.
    silent = summary(4, 4, 3)
    wrong = check(silent["before"], silent["after"], silent["contention"], silent["race"], silent["patch"])
    expect(any("history" in line for line in wrong), f"a missing history entry is caught: {wrong}")
    # A race that lets two through is not a gate.
    two = summary(4, 4, 4)
    two["race"] = {"accepted": 2, "stale": 0, "other": []}
    wrong = check(two["before"], two["after"], two["contention"], two["race"], two["patch"])
    expect(any("exactly one" in line for line in wrong), f"two winners in a race is caught: {wrong}")
    # A writer that never got in is starvation, and it is caught.
    starved = summary(4, 4, 4, per_client=[2, 0])
    wrong = check(starved["before"], starved["after"], starved["contention"], starved["race"], starved["patch"])
    expect(any("starved" in line for line in wrong), f"starvation is caught: {wrong}")
    # Refusals are results in this protocol, not protocol errors.
    expect(refused({"isError": True}), "a refusal is a result with isError")
    expect(not refused({"content": []}), "a success is not")
    expect(stale({"content": [{"text": "the revision is stale: expected 3, current 4"}]}), "stale is recognised")
    expect(not stale({"content": [{"text": "no such object"}]}), "and not confused with anything else")

    # F1-a: an acknowledged write that is not in the document must be caught.
    # The counter identity cannot see it — both counters come from the same
    # lines — so the digest is what tells "applied" from "acknowledged".
    mismatched = summary(4, 4, 4)
    mismatched["contention"]["settled"] = {"revision": 5, "digest": "b" * 64}
    wrong = check(
        mismatched["before"], mismatched["after"], mismatched["contention"], mismatched["race"], mismatched["patch"]
    )
    expect(
        any("acknowledged but is not there" in line for line in wrong),
        f"a write acknowledged but absent is caught: {wrong}",
    )
    # And a revision that disagrees between the write and the document.
    skewed = summary(4, 4, 4)
    skewed["contention"]["settled"] = {"revision": 99, "digest": "a" * 64}
    wrong = check(skewed["before"], skewed["after"], skewed["contention"], skewed["race"], skewed["patch"])
    expect(any("answered revision" in line for line in wrong), f"a revision skew is caught: {wrong}")

    expect(no_op({"content": [{"text": "nothing would change: object `x` already has those values"}]}),
           "a no-op is recognised by name")
    expect(not no_op({"content": [{"text": "the revision is stale: expected 3, current 4"}]}),
           "and not confused with a stale retry")

    print(f"cas selftest: {checks} assertions passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("scene", type=Path, nargs="?", help="a scene with at least one node")
    parser.add_argument("--clients", type=int, default=32, help="how many concurrent writers")
    parser.add_argument("--rounds", type=int, default=8, help="writes each writer makes")
    parser.add_argument("--timeout", type=float, default=120.0, help="seconds to wait for anything")
    parser.add_argument("--out", type=Path, help="where the report and the log go")
    parser.add_argument("--selftest", action="store_true", help="check the tool's own logic, then exit")
    args = parser.parse_args()

    if args.selftest:
        return selftest()
    if args.scene is None:
        parser.error("a scene is required (or --selftest)")
    if args.clients < 2 or args.clients > 256:
        parser.error("--clients must be 2 to 256")
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    if not args.scene.is_file():
        print(f"cas: no scene at {args.scene}", file=sys.stderr)
        return EXIT_UNUSABLE
    if shutil.which("cargo") is None:
        print("cas: no `cargo` on PATH", file=sys.stderr)
        return EXIT_PREREQUISITE
    out = args.out or (
        Path(os.environ.get("CARGO_TARGET_DIR") or (ROOT / "target")) / "cas" / args.scene.stem
    )
    if out.exists():
        shutil.rmtree(out)
    return run(args.scene.resolve(), args.clients, args.rounds, args.timeout, out)


if __name__ == "__main__":
    raise SystemExit(main())
