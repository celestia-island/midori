# The object-level protocol

`midori-mcp` is a closed set of verbs over a scene document. It says what to
change, not what to render: a verb names an object, a key or an axis, and the
answer names the object, the revision and the digest. Nothing here knows about
frames, windows, sessions or handshakes, which is why the protocol revision can
move without touching the verbs and why a host can serve them over any channel.

The one place that knows what a request must carry is `wire`: one JSON-RPC
message per line in, the lines to write out. It performs no I/O of its own, so
every rule there is tested without a process.

## The revision

```rust
pub const PROTOCOL_REVISION: &str = "2026-07-28";
```

That line in `packages/midori-mcp/src/lib.rs` is the protocol's single source of
truth: moving to a newer revision is a change to it and a check of what the
changelog says moved. The test harnesses under `tools/` and the session specs
under `scenes/mcp/` carry the same date in their own constants, because they
speak to the server from outside it.

`2026-07-28` made the protocol stateless. There is no `initialize` handshake:
every request carries its protocol version and the client's capabilities in
`_meta`, a server answers `server/discover`, and every result says what it is
with `resultType`. `ping` and protocol sessions are gone.

The server is nonetheless dual-era. A client that opens with `initialize` is put
on the older, handshake-based semantics for as long as the connection lasts; the
revisions it accepts that way are `2025-11-25`, `2025-06-18`, `2025-03-26` and
`2024-11-05`. A request carrying the per-request `_meta` is served statelessly.

## What a request must carry

On the stateless semantics, every request's `params._meta` must contain:

- `io.modelcontextprotocol/protocolVersion`, the revision the caller speaks;
- `io.modelcontextprotocol/clientCapabilities`, an object, possibly empty.

A request missing either is rejected with `-32602`. A revision this server does
not speak is rejected with `-32022`, and the answer names the ones it does.
`server/discover` reports `supportedVersions`, the capabilities
(`{"tools": {}}`) and instructions for a model. `tools/list` answers the eleven
tools with `ttlMs` and `cacheScope` at the top of the result, not in `_meta`.

A result is `structuredContent` — the verb's own JSON — plus the same JSON as
one text block for clients that read only text. A verb that refuses is a
*result* with `isError: true`, because a refusal is the model's to fix, not the
transport's to give up on.

## The eleven verbs

| Verb | Intent | Refuses |
| --- | --- | --- |
| `scene.describe` | Id, revision, digest, camera mode, object count, and the cameras it names. | Nothing; reads only. |
| `object.get` | One object by id: kind, transform, config. | An id no object has. |
| `object.query` | Objects by id, by kind and one config field; 50 by default. | An id no object has. |
| `scene.diff` | What changed between two revisions. | A revision not in the history. |
| `object.spawn` | A new object: kind, config, position. | A stale revision, a used id, a rejected write. |
| `object.update` | Existing config keys, or axes. | A stale revision, a key it lacks, a no-op. |
| `scene.validate` | The document checked, plugins included. | Nothing; reports only. |
| `object.destroy` | One object, with its subtree. | A stale revision, a missing id, no confirmation. |
| `scene.transaction` | Several operations, all or none. | A stale revision, over 20 ops, a no-op. |
| `scene.history` | `list`, `undo` or `redo`. | A step past either end of the history. |
| `scene.shot` | One picture of the scene as it stands: its digest and the file; inline on request. | A camera the scene does not name, a digest it is past, a name that is not one `.png` beside the scene, or no renderer wired. |

Each tool is published under its underscore name (`scene_describe`, not `scene.describe`), and `tools/call` still accepts the older dotted spellings as aliases for the same verbs.

`binding.attach` is not among them. It needs a data source to attach to, and the
engine has none yet, so the tenth verb is `scene.validate` rather than a verb
that does nothing.

## Taking a picture

`scene.shot` photographs the scene as it stands and consumes no revision: the
answer carries the picture's digest (`sha256:` of the PNG's own bytes — two
engines that agree on the document can still disagree on a pixel), the revision
and the document digest it read, the camera, the instant, the size, and where
the file stands. By default the picture itself stays out of the answer — a
session that reads a scene does not need every picture of it in the transcript —
and `inline: true` adds it as `png_b64`.

`camera` names a `[[cameras]]` entry; without it the window camera is shot, at
the window's size. `at` pins the scene's clock, in seconds, exactly as
`midori render --at` does: the same camera at the same instant hashes the same,
on the same machine, whatever else the renderer was doing. `expect_digest`
refuses the shot when the document is no longer the one the caller read.
`out_path` names the file, one `.png` beside the scene; unnamed, the shot
names itself `shot-<at>.png`, so two shots of one instant land in one file.

A shot needs a renderer. This crate works on documents alone: whoever opens the
scene wires one — the binary behind `midori run --serve-mcp` photographs with
its own `midori render --at` lane, run as a child process on a copy of the
document written beside the scene. Without one, the verb refuses rather than
pretends.

## Confirmation

`object.destroy` cannot be undone by replaying a document, so it needs a person
to agree. On the stateless semantics that is the protocol's own two-pass flow: a
first call is answered with `resultType: "input_required"` and an
`inputRequests.confirm` describing an `elicitation/create` with a yes-or-no
schema, plus a signed `requestState`; the client retries the same call with the
answer in `inputResponses.confirm` and the `requestState` it was given.

Whatever the caller wrote under `confirm_token` is removed before the verb sees
it, and the published schema for `object.destroy` has no such field: a string
anyone can write is not a person agreeing. The `requestState` is an HMAC over
the request it was issued for and expires after 300 seconds, so an answer given
for one object cannot be reused for another. If the client did not say it can
put a question to the user, the call is refused rather than performed.

On the older semantics the server emits the question itself as a request on the
same stream and finishes the call when the answer arrives.

## Revisions, history and undo

A scene opens at revision 1. Every accepted write makes exactly one revision:
a transaction with five operations is one revision, and a refusal consumes
none — what a caller is told it changed is exactly what a replay reproduces.

Every write names `expect_revision`. A write that names any other revision is
refused with the revision the scene is at and changes nothing, so two writers
cannot silently overwrite each other. `scene.diff` reads the documents the
history holds by revision, and the history holds one per revision.

A patch may only touch what is paintable. `id`, `kind` and `children` are
structure, and a config key the object does not already have is refused, so a
plugin's configuration cannot be invented from outside. A write may also not
leave the scene with a problem it does not have: the issues of the document
after the write are compared with those admitted before it, which is why a
scene with two broken objects can be repaired one write at a time.

`scene.history` moves the reading position one revision at a time. Undo restores
the document that revision held, rather than reversing a diff; redo walks back
forward. A write after an undo starts a new line of history instead of
resurrecting the branch that was undone.

Each revision's digest is the SHA-256 of the document's TOML (`sha256`, the
`digest_algorithm` `scene.describe` reports). Two engines that agree on the
document agree on the digest, whatever they drew.

## Attaching a transport

The verbs say nothing about how they are reached. `wire::Server` reads one line,
edits a `SceneState`, and returns the lines to write — `Outcome::Lines` or
`Outcome::Quiet`. A host supplies the byte stream and the framing (one JSON-RPC
message per line), and calls `handle` for each line.

The binary does exactly that for standard input and output behind
`midori run --serve-mcp`: a thread reads a line, hands it to a `LiveScene`, and
writes what comes back, one flush per message. Closing the input is how the
client says it is done, and the window then closes. A host that would rather use
an HTTP or websocket transport implements the same loop; nothing in the verbs
changes.

## The HTTP face

The same wire answers on a minimal HTTP/1.1 listener too, for the connectors
that open one connection per call: `midori run --serve-mcp-http 127.0.0.1:3024`,
beside `--serve-mcp` or instead of it. The two faces share the one scene, and
each keeps a server of its own. A call is one `POST /mcp` whose body is exactly
one JSON-RPC object, and the answer is one JSON object, `Content-Type:
application/json` — never an event stream, so a client that reads `resp.json()`
needs nothing else. A message that asks for no answer is answered with `204`
and no body; `GET /health` answers `200` for a readiness probe; any other
method on `/mcp` is `405`; any other path is `404`; a request that cannot be
parsed is `400`; a body larger than 8 MiB is `413`. The body is read by
`Content-Length` alone.

The listener takes loopback addresses only, and this first slice takes no
credentials: it is for the connectors on this machine. An address that is not
loopback is refused before the window opens.

One process is one server, for as long as the listener lives, and that is what
makes two eras behave on a face of unrelated POSTs. A connector that opens with
`initialize` puts the *whole face* on the older, handshake-based semantics, and
every later POST is served that way — the era is sticky, and no POST on this
face carries the `_meta` that would say otherwise. For the single loopback
consumer this face exists for, that is the right shape. The price is
`object.destroy`. The older semantics interrupt a verb that needs a person's
agreement with a question, and over this face the question *is* the answer: the
POST that called the verb is answered with an `elicitation/create` request —
an object that carries a `method` and no `result`. A stateless connector, one
POST and one response read, cannot complete the confirmation, and one that
reads `result` will take the question for a success; a connector that never
said it can ask is refused outright instead. A client that does the reverse —
sending the question on as the next POST's JSON-RPC response — does complete
the verb: the wire settles an answer arriving in a later POST the same way it
settles one arriving on the same connection.

See also: [the command line](cli.md) · [architecture](architecture.md)
